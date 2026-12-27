//! AST → MIR lowering (M18).
//!
//! The lowering consumes the typed AST produced by the M1 checker: expression
//! types come from [`TypeTable`], so this stage never re-runs inference.
//!
//! Scope of this first M18 cut (documented so coverage is not overstated):
//!
//! * free functions without generic parameters;
//! * inherent/trait `impl` methods addressed by `tess_m_<type>_<method>`;
//! * scalar types, `String`, `[T]`, `[T; N]`, structs, enums and
//!   `Option`/`Result`;
//! * `let`/`var`, assignment (including compound assignment), `if`/`while`/
//!   `for`/`match`, `return`/`break`/`continue`, blocks;
//! * literals, paths, direct/indirect calls, method calls, field access,
//!   indexing, unary/binary operators, casts, array/struct literals.
//!
//! Constructs that need monomorphisation (generic functions) and closures are
//! rejected with `E4008` instead of being silently degraded, matching the
//! "no silent fallback" rule of the v0.5 plan. `?` propagation lowers to a
//! tag check with an early `return` (M22H).
//!
//! Addressable locals are stack slots; every expression result is a
//! single-assignment virtual register. ARC insertion is intentionally deferred
//! to the MIR optimisation/runtime stages (M19–M21): this pass keeps ownership
//! information implicit, exactly like the current LLVM lowering does.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};

use crate::ast::*;
use crate::check::TypeTable;
use crate::diagnostic::Diagnostic;
use crate::mir::*;
use crate::span::Span;
use crate::ty::{FloatTy, IntTy, Ty};

/// Lower a typed program into MIR. Any unsupported construct produces a
/// diagnostic and the whole program is rejected (no partial `.mir`).
pub fn lower_program(
    program: &Program,
    table: &TypeTable,
    target: &str,
) -> Result<MirProgram, Vec<Diagnostic>> {
    lower_program_with_externs(program, table, target, &HashSet::new(), &HashMap::new())
}

/// Lower a typed program while treating `extern_names` as compiler-generated
/// declarations (empty bodies are skipped) and mapping calls through
/// `extern_symbols` to their real platform symbols. M21A uses this for
/// `tessrc build-runtime`; ordinary user builds pass empty maps.
pub fn lower_program_with_externs(
    program: &Program,
    table: &TypeTable,
    target: &str,
    extern_names: &HashSet<String>,
    extern_symbols: &HashMap<String, String>,
) -> Result<MirProgram, Vec<Diagnostic>> {
    lower_program_impl(
        program,
        table,
        target,
        extern_names,
        extern_symbols,
        false,
    )
}

/// Lower a typed program. `source_loc` markers are always emitted (v0.5 M24
/// fourth slice) so panic reports work without `--debug`; this entry point is
/// retained for call-site compatibility and produces the same MIR as
/// [`lower_program`].
pub fn lower_program_debug(
    program: &Program,
    table: &TypeTable,
    target: &str,
) -> Result<MirProgram, Vec<Diagnostic>> {
    lower_program(program, table, target)
}

/// Lower a typed program for `tessrc test` (v0.5 M22C).
///
/// Root-module `test` blocks become `tess_test_<index>` MIR functions in source
/// order; ordinary `build`/`run` keeps using [`lower_program`], which skips
/// them. The test index matches the order the CLI reports in its TAP/JSON
/// summary and is passed to the executable as `argv[1]`.
pub fn lower_test_program(
    program: &Program,
    table: &TypeTable,
    target: &str,
) -> Result<MirProgram, Vec<Diagnostic>> {
    lower_program_impl(
        program,
        table,
        target,
        &HashSet::new(),
        &HashMap::new(),
        true,
    )
}

/// Lower root-module test blocks. Produces the same MIR as
/// [`lower_test_program`] (v0.5 M24 fourth slice).
pub fn lower_test_program_debug(
    program: &Program,
    table: &TypeTable,
    target: &str,
) -> Result<MirProgram, Vec<Diagnostic>> {
    lower_test_program(program, table, target)
}

fn lower_program_impl(
    program: &Program,
    table: &TypeTable,
    target: &str,
    extern_names: &HashSet<String>,
    extern_symbols: &HashMap<String, String>,
    include_tests: bool,
) -> Result<MirProgram, Vec<Diagnostic>> {
    let decls = DeclInfo::collect(program);
    let mut module = MirProgram::new(target);
    let mut diagnostics = Vec::new();
    let mut test_index = 0usize;
    // Program-wide ordinal for raised lambdas (`tess_lambda_<n>`), matching
    // the legacy self-hosted codegen's naming and the Tess mirror.
    let lambda_seq = Cell::new(0usize);
    // Shared specialisation registry for generic free functions (M23C 27th
    // slice).
    let mono = MonoState::default();

    for decl in &program.decls {
        match decl {
            Decl::Fn(function) => {
                if function.is_extern || extern_names.contains(&function.name.name) {
                    continue;
                }
                // Generic free functions are lowered on demand at their call
                // sites (M23C 27th slice); an unused generic emits nothing.
                if function.generics.is_some() {
                    continue;
                }
                lower_function(
                    program,
                    table,
                    &decls,
                    None,
                    function,
                    extern_symbols,
                    &mut module,
                    &mut diagnostics,
                    &lambda_seq,
                    &mono,
                    HashMap::new(),
                    &[],
                    None,
                );
            }
            Decl::Impl(implementation) => {
                // Impl-level generic blocks are lowered per concrete self type
                // at their call sites (v0.5 M23C 34th slice).
                if implementation
                    .generics
                    .as_ref()
                    .map(|generics| !generics.params.is_empty())
                    .unwrap_or(false)
                {
                    continue;
                }
                let self_name = type_expr_name(&implementation.self_ty);
                for method in &implementation.methods {
                    // Generic impl methods are lowered on demand at their call
                    // sites instead of eagerly (M23C 33rd slice).
                    if method.generics.is_some() {
                        continue;
                    }
                    lower_function(
                        program,
                        table,
                        &decls,
                        self_name.as_deref(),
                        method,
                        extern_symbols,
                        &mut module,
                        &mut diagnostics,
                        &lambda_seq,
                        &mono,
                        HashMap::new(),
                        &[],
                        None,
                    );
                }
                // Lower omitted trait default methods after the provided
                // ones, in trait declaration order (v0.5 M23C 35th slice).
                if let Some(self_name) = self_name.as_deref() {
                    if let Some(trait_name) =
                        implementation.trait_ty.as_ref().and_then(type_expr_path_name)
                    {
                        if let Some(trait_def) = decls.traits.get(&trait_name) {
                            let empty: &[TypeExpr] = &[];
                            let trait_args = implementation
                                .trait_ty
                                .as_ref()
                                .map(|ty| type_expr_args(ty))
                                .unwrap_or(empty);
                            let trait_subst: Vec<(String, TypeExpr)> = trait_def
                                .generics
                                .iter()
                                .cloned()
                                .zip(trait_args.iter().cloned())
                                .collect();
                            for default in &trait_def.defaults {
                                if implementation.methods.iter().any(|method| {
                                    method.name.name == default.sig.name.name
                                }) {
                                    continue;
                                }
                                let decl = default_method_decl(&default.sig, &default.body);
                                lower_function(
                                    program,
                                    table,
                                    &decls,
                                    Some(self_name),
                                    &decl,
                                    extern_symbols,
                                    &mut module,
                                    &mut diagnostics,
                                    &lambda_seq,
                                    &mono,
                                    HashMap::new(),
                                    &trait_subst,
                                    None,
                                );
                            }
                        }
                    }
                }
            }
            Decl::Test(test) if include_tests => {
                lower_test(
                    program,
                    table,
                    &decls,
                    test_index,
                    test,
                    extern_symbols,
                    &mut module,
                    &mut diagnostics,
                    &lambda_seq,
                    &mono,
                );
                test_index += 1;
            }
            Decl::Const(_)
            | Decl::TypeAlias(_)
            | Decl::Struct(_)
            | Decl::Enum(_)
            | Decl::Trait(_)
            | Decl::Test(_)
            | Decl::Import(_) => {}
        }
    }

    if !diagnostics.is_empty() {
        diagnostics.sort_by(|a, b| {
            (a.span.start.line, a.span.start.column, a.code).cmp(&(
                b.span.start.line,
                b.span.start.column,
                b.code,
            ))
        });
        return Err(diagnostics);
    }

    Ok(module)
}

/// Rename function symbols and direct call targets. Used by `build-runtime` to
/// expose `pub fn tess_alloc` as the C symbol `tess_alloc`; deterministic and
/// applied after lowering, before verification.
pub fn rename_symbols(program: &mut MirProgram, map: &HashMap<String, String>) {
    if map.is_empty() {
        return;
    }
    for function in &mut program.functions {
        if let Some(new) = map.get(&function.symbol) {
            function.symbol = new.clone();
        }
        for block in &mut function.blocks {
            for instr in &mut block.instrs {
                if let MirInstr::Call { symbol, .. } = instr {
                    if let Some(new) = map.get(symbol) {
                        *symbol = new.clone();
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Declaration information
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct StructDef {
    /// Declared type parameters, in declaration order (v0.5 M23C 34th slice).
    generics: Vec<String>,
    fields: Vec<(String, TypeExpr, Option<Expr>)>,
}

#[derive(Debug, Clone)]
struct EnumDef {
    /// Declared type parameters, in declaration order (v0.5 M23C 38th slice);
    /// used to resolve direct `Map` payloads of generic enums.
    generics: Vec<String>,
    variants: Vec<(String, Vec<TypeExpr>)>,
}

#[derive(Debug, Clone)]
struct ImplGenericMethod {
    /// Declared self-type pattern (`Box<T>`) used to bind impl parameters.
    self_ty: TypeExpr,
    /// Impl-level type parameters, in declaration order.
    impl_generics: Vec<String>,
    method: FnDecl,
    /// Trait type parameters and the corresponding impl-header arguments for
    /// an omitted default method (v0.5 M23C 36th slice). Empty for explicit
    /// methods; the default body's `T`/`Self` annotations are resolved
    /// per impl at instantiation.
    trait_subst: Vec<(String, TypeExpr)>,
}

#[derive(Debug, Clone, Default)]
struct DeclInfo {
    structs: BTreeMap<String, StructDef>,
    enums: BTreeMap<String, EnumDef>,
    functions: BTreeMap<String, bool>,
    /// Generic free functions, kept as declarations so call sites can
    /// instantiate them on demand (M23C 27th slice).
    generic_functions: BTreeMap<String, FnDecl>,
    /// Declared return types of free functions (generic and non-generic),
    /// used by the conservative receiver-type resolver (v0.5 M23C 102nd
    /// slice).
    function_returns: BTreeMap<String, TypeExpr>,
    /// Declared return types of methods keyed `Type::method` (concrete,
    /// method-level generic, impl-level generic base keys and trait defaults),
    /// used by the conservative receiver-type resolver (v0.5 M23C 102nd
    /// slice). Generic type parameters are kept unsubstituted, so a return
    /// type that stays a bare type parameter resolves to an unknown receiver.
    method_returns: BTreeMap<String, TypeExpr>,
    /// Rewritten `Type::method` call path -> lowered function symbol (M23A
    /// bootstrap static methods such as `Lexer::new`).
    methods: BTreeMap<String, String>,
    /// Generic `impl` methods keyed `Type::method`, kept as declarations so
    /// call sites can monomorphise them on demand (M23C 33rd slice). The value
    /// stores the owner type name (for `tess_m_*` symbols and `Self`) plus the
    /// declaration.
    generic_methods: BTreeMap<String, (String, FnDecl)>,
    /// Methods of impl-level generic blocks (`impl<T> Box<T>`), keyed by the
    /// base type name, lowered on demand per concrete self type (v0.5 M23C
    /// 34th slice).
    impl_generic_methods: BTreeMap<String, Vec<ImplGenericMethod>>,
    /// Declared constants (module-qualified after v0.4 rewriting). The value
    /// expression is lowered at each reference site (M24).
    consts: BTreeMap<String, (TypeExpr, Expr)>,
    /// Type aliases (module-qualified); expanded by `resolve_type_expr`.
    aliases: BTreeMap<String, TypeExpr>,
    /// Trait declarations with default method bodies (v0.5 M23C 35th slice).
    traits: BTreeMap<String, TraitDef>,
    /// Non-generic free functions whose every return expression produces a
    /// freshly constructed object (v0.5 M23C 92nd slice).
    fresh_functions: HashSet<String>,
    /// Concrete `impl` methods (`Type::method` keys) whose every return
    /// expression produces a freshly constructed object (v0.5 M23C 92nd
    /// slice).
    fresh_methods: HashSet<String>,
    /// `extern fn` declarations (v0.6.1): declaration name -> bare C symbol.
    extern_functions: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default)]
struct TraitDef {
    generics: Vec<String>,
    defaults: Vec<TraitDefaultMethod>,
}

#[derive(Debug, Clone)]
struct TraitDefaultMethod {
    sig: FnSig,
    body: Block,
}

impl DeclInfo {
    fn collect(program: &Program) -> Self {
        let mut info = DeclInfo::default();
        // Traits may be declared after their impls; collect defaults first so
        // impl method tables can register omitted methods (v0.5 M23C 35th
        // slice).
        for decl in &program.decls {
            if let Decl::Trait(item) = decl {
                let generics = item
                    .generics
                    .as_ref()
                    .map(|generics| {
                        generics
                            .params
                            .iter()
                            .map(|param| param.name.name.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                let defaults = item
                    .methods
                    .iter()
                    .filter_map(|method| {
                        method.default.as_ref().map(|body| TraitDefaultMethod {
                            sig: method.sig.clone(),
                            body: body.clone(),
                        })
                    })
                    .collect();
                info.traits.insert(
                    item.name.name.clone(),
                    TraitDef { generics, defaults },
                );
            }
        }
        for decl in &program.decls {
            match decl {
                Decl::Struct(item) => {
                    info.structs.insert(
                        item.name.name.clone(),
                        StructDef {
                            generics: item
                                .generics
                                .as_ref()
                                .map(|generics| {
                                    generics
                                        .params
                                        .iter()
                                        .map(|param| param.name.name.clone())
                                        .collect()
                                })
                                .unwrap_or_default(),
                            fields: item
                                .fields
                                .iter()
                                .map(|field| {
                                    (
                                        field.name.name.clone(),
                                        field.ty.clone(),
                                        field.default.clone(),
                                    )
                                })
                                .collect(),
                        },
                    );
                }
                Decl::Enum(item) => {
                    info.enums.insert(
                        item.name.name.clone(),
                        EnumDef {
                            generics: item
                                .generics
                                .as_ref()
                                .map(|generics| {
                                    generics
                                        .params
                                        .iter()
                                        .map(|param| param.name.name.clone())
                                        .collect()
                                })
                                .unwrap_or_default(),
                            variants: item
                                .variants
                                .iter()
                                .map(|variant| (variant.name.name.clone(), variant.payload.clone()))
                                .collect(),
                        },
                    );
                }
                Decl::Const(item) => {
                    info.consts
                        .insert(item.name.name.clone(), (item.ty.clone(), item.value.clone()));
                }
                Decl::TypeAlias(item) => {
                    info.aliases
                        .insert(item.name.name.clone(), item.ty.clone());
                }
                Decl::Fn(item) => {
                    info.functions
                        .insert(item.name.name.clone(), item.generics.is_some());
                    info.function_returns
                        .insert(item.name.name.clone(), item.ret.clone());
                    if item.is_extern {
                        let bare = item
                            .name
                            .name
                            .rsplit("::")
                            .next()
                            .unwrap_or(item.name.name.as_str())
                            .to_string();
                        info.extern_functions
                            .insert(item.name.name.clone(), bare);
                        continue;
                    }
                    if item.generics.is_some() {
                        info.generic_functions
                            .insert(item.name.name.clone(), item.clone());
                    }
                }
                Decl::Impl(implementation) => {
                    let impl_generics: Vec<String> = implementation
                        .generics
                        .as_ref()
                        .map(|generics| {
                            generics
                                .params
                                .iter()
                                .map(|param| param.name.name.clone())
                                .collect()
                        })
                        .unwrap_or_default();
                    if let Some(self_name) = type_expr_name(&implementation.self_ty) {
                        if !impl_generics.is_empty() {
                            // Impl-level generics are monomorphised per
                            // concrete self type (v0.5 M23C 34th slice).
                            let base = base_type_name(&self_name).to_string();
                            // Omitted trait defaults are monomorphised like
                            // explicit methods; their signatures are rewritten
                            // with the impl-header trait arguments so call
                            // sites can infer independent impl parameters
                            // (v0.5 M23C 36th slice).
                            let mut defaults: Vec<(FnDecl, Vec<(String, TypeExpr)>)> = Vec::new();
                            if let Some(trait_name) = implementation
                                .trait_ty
                                .as_ref()
                                .and_then(type_expr_path_name)
                            {
                                if let Some(trait_def) = info.traits.get(&trait_name).cloned() {
                                    let trait_args = implementation
                                        .trait_ty
                                        .as_ref()
                                        .map(|ty| type_expr_args(ty).to_vec())
                                        .unwrap_or_default();
                                    let trait_subst: Vec<(String, TypeExpr)> = trait_def
                                        .generics
                                        .iter()
                                        .cloned()
                                        .zip(trait_args.into_iter())
                                        .collect();
                                    for default in &trait_def.defaults {
                                        if implementation.methods.iter().any(|method| {
                                            method.name.name == default.sig.name.name
                                        }) {
                                            continue;
                                        }
                                        let mut decl = default_method_decl(&default.sig, &default.body);
                                        for param in &mut decl.params {
                                            if let Some(ty) = &param.ty {
                                                param.ty = Some(subst_type_expr(ty, &trait_subst));
                                            }
                                        }
                                        decl.ret = subst_type_expr(&decl.ret, &trait_subst);
                                        defaults.push((decl, trait_subst.clone()));
                                    }
                                }
                            }
                            let entry = info
                                .impl_generic_methods
                                .entry(base.clone())
                                .or_default();
                            for method in &implementation.methods {
                                info.method_returns.insert(
                                    format!("{base}::{}", method.name.name),
                                    method.ret.clone(),
                                );
                                entry.push(ImplGenericMethod {
                                    self_ty: implementation.self_ty.clone(),
                                    impl_generics: impl_generics.clone(),
                                    method: method.clone(),
                                    trait_subst: Vec::new(),
                                });
                            }
                            for (method, trait_subst) in defaults {
                                info.method_returns.insert(
                                    format!("{base}::{}", method.name.name),
                                    method.ret.clone(),
                                );
                                entry.push(ImplGenericMethod {
                                    self_ty: implementation.self_ty.clone(),
                                    impl_generics: impl_generics.clone(),
                                    method,
                                    trait_subst,
                                });
                            }
                            continue;
                        }
                        for method in &implementation.methods {
                            let key = format!("{self_name}::{}", method.name.name);
                            info.method_returns
                                .insert(key.clone(), method.ret.clone());
                            if method.generics.is_some() {
                                // Generic methods are lowered on demand at
                                // their call sites (M23C 33rd slice).
                                info.generic_methods
                                    .insert(key, (self_name.clone(), method.clone()));
                            } else {
                                info.methods.insert(
                                    key,
                                    format!(
                                        "tess_m_{}_{}",
                                        sanitize(&self_name),
                                        method.name.name
                                    ),
                                );
                            }
                        }
                        // Omitted trait default methods resolve to the same
                        // `tess_m_<Type>_<method>` symbol as provided methods
                        // (v0.5 M23C 35th slice).
                        if let Some(trait_ty) = implementation.trait_ty.as_ref() {
                            if let Some(trait_name) = type_expr_path_name(trait_ty) {
                                if let Some(trait_def) = info.traits.get(&trait_name).cloned() {
                                    let trait_subst: Vec<(String, TypeExpr)> =
                                        trait_def
                                            .generics
                                            .iter()
                                            .cloned()
                                            .zip(type_expr_args(trait_ty).iter().cloned())
                                            .collect();
                                    for default in &trait_def.defaults {
                                        if implementation
                                            .methods
                                            .iter()
                                            .any(|method| {
                                                method.name.name == default.sig.name.name
                                            })
                                        {
                                            continue;
                                        }
                                        let key = format!(
                                            "{self_name}::{}",
                                            default.sig.name.name
                                        );
                                        info.method_returns.insert(
                                            key.clone(),
                                            subst_type_expr(&default.sig.ret, &trait_subst),
                                        );
                                        info.methods.insert(
                                            key,
                                            format!(
                                                "tess_m_{}_{}",
                                                sanitize(&self_name),
                                                default.sig.name.name
                                            ),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        info.compute_fresh_returns(program);
        info
    }

    /// Conservatively prove which free functions (including generic ones),
    /// concrete `impl` methods (including method-level generics), impl-level
    /// generic block methods and omitted trait default methods always return a
    /// freshly constructed object (v0.5 M23C 92nd/95th/96th/97th/98th/99th/101st/102nd
    /// slices). A function qualifies only when it has at least one explicit
    /// `return`, every return expression is a fresh constructor, fresh-returning
    /// call, proven fresh local binding, known-receiver proven fresh method
    /// call or `self` method call, and the body contains no `?`/unsafe block
    /// that could return an aliased or non-local value. The fixed point lets
    /// wrapper functions delegate to already-proven callees; alias/projection/
    /// `?` returns stay leak-safe. Impl-level generic block methods are keyed
    /// by their base type name (`Box::make`, 97th slice).
    fn compute_fresh_returns(&mut self, program: &Program) {
        let mut fresh_fns: HashSet<String> = HashSet::new();
        let mut fresh_methods: HashSet<String> = HashSet::new();
        // Plugin surface externs (`<api>::__tess_ffi_<name>`) are backed by
        // the generated bridge, which always allocates a fresh `Result`
        // block (`tess_abi_result_ok`) per call (v0.6.16).
        for decl in &program.decls {
            if let Decl::Fn(function) = decl {
                if function.is_extern
                    && function.name.name.contains("__tess_ffi_")
                {
                    fresh_fns.insert(function.name.name.clone());
                }
            }
        }
        loop {
            let mut changed = false;
            for decl in &program.decls {
                match decl {
                    Decl::Fn(function) => {
                        let name = function.name.name.clone();
                        if !self.functions.contains_key(&name)
                            || fresh_fns.contains(&name)
                        {
                            continue;
                        }
                        if self.fn_body_returns_fresh(
                            &function.body,
                            &function.params,
                            None,
                            &fresh_fns,
                            &fresh_methods,
                        ) {
                            fresh_fns.insert(name);
                            changed = true;
                        }
                    }
                    Decl::Impl(implementation) => {
                        let Some(self_name) = type_expr_name(&implementation.self_ty)
                        else {
                            continue;
                        };
                        let impl_generic = implementation
                            .generics
                            .as_ref()
                            .map(|generics| !generics.params.is_empty())
                            .unwrap_or(false);
                        if impl_generic {
                            // Impl-level generic block methods are
                            // monomorphised per concrete self type and keyed
                            // by their base type name (v0.5 M23C 97th slice).
                            let base = base_type_name(&self_name).to_string();
                            if !self.impl_generic_methods.contains_key(&base) {
                                continue;
                            }
                            for method in &implementation.methods {
                                let key = format!("{base}::{}", method.name.name);
                                if fresh_methods.contains(&key) {
                                    continue;
                                }
                                if self.fn_body_returns_fresh(
                                    &method.body,
                                    &method.params,
                                    Some(&base),
                                    &fresh_fns,
                                    &fresh_methods,
                                ) {
                                    fresh_methods.insert(key);
                                    changed = true;
                                }
                            }
                            if let Some(trait_name) = implementation
                                .trait_ty
                                .as_ref()
                                .and_then(type_expr_path_name)
                            {
                                let defaults = self
                                    .traits
                                    .get(&trait_name)
                                    .map(|trait_def| trait_def.defaults.clone())
                                    .unwrap_or_default();
                                for default in defaults {
                                    if implementation.methods.iter().any(|method| {
                                        method.name.name == default.sig.name.name
                                    }) {
                                        continue;
                                    }
                                    let key =
                                        format!("{base}::{}", default.sig.name.name);
                                    if fresh_methods.contains(&key) {
                                        continue;
                                    }
                                    if self.fn_body_returns_fresh(
                                        &default.body,
                                        &default.sig.params,
                                        Some(&base),
                                        &fresh_fns,
                                        &fresh_methods,
                                    ) {
                                        fresh_methods.insert(key);
                                        changed = true;
                                    }
                                }
                            }
                            continue;
                        }
                        for method in &implementation.methods {
                            let key = format!("{self_name}::{}", method.name.name);
                            if !(self.methods.contains_key(&key)
                                || self.generic_methods.contains_key(&key))
                                || fresh_methods.contains(&key)
                            {
                                continue;
                            }
                            if self.fn_body_returns_fresh(
                                &method.body,
                                &method.params,
                                Some(&self_name),
                                &fresh_fns,
                                &fresh_methods,
                            ) {
                                fresh_methods.insert(key);
                                changed = true;
                            }
                        }
                        // Omitted trait default methods are instantiated per
                        // concrete impl under the same `Type::method` key and
                        // share the fresh-return fixed point (v0.5 M23C 95th
                        // slice). Explicitly provided methods were handled
                        // above and keep their own proof.
                        if let Some(trait_name) = implementation
                            .trait_ty
                            .as_ref()
                            .and_then(type_expr_path_name)
                        {
                            let defaults = self
                                .traits
                                .get(&trait_name)
                                .map(|trait_def| trait_def.defaults.clone())
                                .unwrap_or_default();
                            for default in defaults {
                                if implementation.methods.iter().any(|method| {
                                    method.name.name == default.sig.name.name
                                }) {
                                    continue;
                                }
                                let key =
                                    format!("{self_name}::{}", default.sig.name.name);
                                if !self.methods.contains_key(&key)
                                    || fresh_methods.contains(&key)
                                {
                                    continue;
                                }
                                if self.fn_body_returns_fresh(
                                    &default.body,
                                    &default.sig.params,
                                    Some(&self_name),
                                    &fresh_fns,
                                    &fresh_methods,
                                ) {
                                    fresh_methods.insert(key);
                                    changed = true;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            if !changed {
                break;
            }
        }
        self.fresh_functions = fresh_fns;
        self.fresh_methods = fresh_methods;
    }

    /// True when `body` has at least one return, no blocker and every return
    /// expression is proven fresh (v0.5 M23C 92nd/93rd/98th/99th/100th/101st/
    /// 102nd slices). A direct return of a local `let` binding initialized
    /// from a proven fresh expression transfers the binding to the caller
    /// like the lowering `skip_slot` path (98th slice). A method call on a
    /// receiver whose type is known from parameters/locals, `self`, fields,
    /// indices, array literals/repeats, calls with declared return types,
    /// struct literals or path copies joins the proof when the method is
    /// proven fresh (99th–102nd slices).
    fn fn_body_returns_fresh(
        &self,
        body: &Block,
        params: &[Param],
        self_type: Option<&str>,
        fresh_fns: &HashSet<String>,
        fresh_methods: &HashSet<String>,
    ) -> bool {
        let mut locals = FreshLocals::default();
        for param in params {
            if param.name.name == "self" {
                continue;
            }
            let Some(ty) = &param.ty else {
                continue;
            };
            let mut ty_name = receiver_type_name(ty);
            // `Self` in parameters resolves to the current impl self type
            // (v0.5 M23C 112th slice).
            if ty_name == "Self" {
                ty_name = self_type.unwrap_or("").to_string();
            }
            if !ty_name.is_empty() {
                locals
                    .var_types
                    .insert(param.name.name.clone(), ty_name);
            }
        }
        // `self` resolves to the current impl self type so field projections
        // (`self.inner`) can determine their receiver type (v0.5 M23C 100th
        // slice).
        if let Some(self_type) = self_type {
            locals
                .var_types
                .insert("self".to_string(), self_type.to_string());
        }
        self.collect_fresh_locals(
            body,
            &mut locals,
            self_type,
            fresh_fns,
            fresh_methods,
        );
        let mut returns = Vec::new();
        let mut bad_return = false;
        let mut blocker = false;
        let ctx = FreshReturnCtx {
            decls: self,
            self_type,
            fresh_fns,
            fresh_methods,
        };
        collect_fn_returns(
            body,
            &mut returns,
            &mut bad_return,
            &mut blocker,
            &ctx,
        );
        if bad_return || blocker || returns.is_empty() {
            return false;
        }
        returns.iter().all(|expr| {
            self.fresh_return_expr(expr, self_type, fresh_fns, fresh_methods)
                || self.fresh_direct_local_return(expr, &locals)
                || self.fresh_return_receiver_method(
                    expr,
                    &locals.var_types,
                    fresh_methods,
                )
        })
    }

    /// Scan a function body for local `let` bindings that are initialized
    /// from a proven fresh expression and never reassigned or shadowed by a
    /// non-fresh binding (v0.5 M23C 98th slice), plus a conservative name ->
    /// receiver type map for method-call proof (99th slice), including `for`
    /// loop variables (105th slice) and `match` pattern bindings (106th
    /// slice).
    fn collect_fresh_locals(
        &self,
        block: &Block,
        locals: &mut FreshLocals,
        self_type: Option<&str>,
        fresh_fns: &HashSet<String>,
        fresh_methods: &HashSet<String>,
    ) {
        for stmt in &block.stmts {
            match stmt {
                Stmt::Let(item) => {
                    let name = item.name.name.clone();
                    let fresh = self.fresh_return_expr(
                        &item.value,
                        self_type,
                        fresh_fns,
                        fresh_methods,
                    ) || self.fresh_return_receiver_method(
                        &item.value,
                        &locals.var_types,
                        fresh_methods,
                    );
                    if fresh && !locals.tainted.contains(&name) {
                        locals.fresh.insert(name.clone());
                    } else {
                        locals.tainted.insert(name.clone());
                    }
                    let ty_name = item
                        .ty
                        .as_ref()
                        .map(|ty| {
                            let name = receiver_type_name(ty);
                            // `Self` annotations resolve to the current impl
                            // self type (v0.5 M23C 112th slice).
                            if name == "Self" {
                                self_type.unwrap_or("").to_string()
                            } else {
                                name
                            }
                        })
                        .filter(|name| !name.is_empty())
                        .unwrap_or_else(|| {
                            self.expr_receiver_type_name(
                                &item.value,
                                &locals.var_types,
                            )
                        });
                    if ty_name.is_empty() {
                        if locals.var_types.contains_key(&name) {
                            locals.var_types.remove(&name);
                            locals.bad_var_types.insert(name);
                        }
                    } else if !locals.bad_var_types.contains(&name) {
                        match locals.var_types.get(&name) {
                            Some(old) if old != &ty_name => {
                                locals.var_types.remove(&name);
                                locals.bad_var_types.insert(name);
                            }
                            _ => {
                                locals.var_types.insert(name, ty_name);
                            }
                        }
                    }
                }
                Stmt::Assign(item) => {
                    if let ExprKind::Path(path) = &item.target.kind {
                        if path.segments.len() == 1 {
                            let name = path.segments[0].name.clone();
                            locals.tainted.insert(name);
                        }
                    }
                }
                Stmt::If(item) => {
                    self.collect_fresh_if_locals(
                        item,
                        locals,
                        self_type,
                        fresh_fns,
                        fresh_methods,
                    );
                }
                Stmt::While(item) => {
                    self.collect_fresh_locals(
                        &item.body,
                        locals,
                        self_type,
                        fresh_fns,
                        fresh_methods,
                    );
                }
                Stmt::For(item) => {
                    locals.tainted.insert(item.var.name.clone());
                    // Array iteration binds the loop variable to the element
                    // type of the iterable receiver (v0.5 M23C 105th slice);
                    // range loops bind `Int` and stay untyped.
                    if item.range_end.is_none() {
                        let iter_ty = self
                            .expr_receiver_type_name(&item.iter, &locals.var_types);
                        let elem_ty = array_element_type_name(&iter_ty);
                        if !elem_ty.is_empty() {
                            record_fresh_local_type(
                                locals,
                                &item.var.name,
                                &elem_ty,
                            );
                        }
                    }
                    self.collect_fresh_locals(
                        &item.body,
                        locals,
                        self_type,
                        fresh_fns,
                        fresh_methods,
                    );
                }
                Stmt::Match(item) => {
                    // Pattern bindings inherit the scrutinee's known type
                    // (Option/Result payloads, declared enum variant payloads
                    // and value-binding patterns) (v0.5 M23C 106th slice).
                    let scrutinee_ty = self.expr_receiver_type_name(
                        &item.scrutinee,
                        &locals.var_types,
                    );
                    for arm in &item.arms {
                        if let Some(pattern) = &arm.pattern {
                            taint_pattern_names(pattern, locals);
                            self.bind_pattern_types(
                                pattern,
                                &scrutinee_ty,
                                locals,
                            );
                        }
                        self.collect_fresh_locals(
                            &arm.body,
                            locals,
                            self_type,
                            fresh_fns,
                            fresh_methods,
                        );
                    }
                }
                Stmt::Block(inner) => {
                    self.collect_fresh_locals(
                        inner,
                        locals,
                        self_type,
                        fresh_fns,
                        fresh_methods,
                    );
                }
                _ => {}
            }
        }
    }

    fn collect_fresh_if_locals(
        &self,
        item: &IfStmt,
        locals: &mut FreshLocals,
        self_type: Option<&str>,
        fresh_fns: &HashSet<String>,
        fresh_methods: &HashSet<String>,
    ) {
        self.collect_fresh_locals(
            &item.then_block,
            locals,
            self_type,
            fresh_fns,
            fresh_methods,
        );
        match &item.else_branch {
            Some(ElseBranch::ElseIf(nested)) => {
                self.collect_fresh_if_locals(
                    nested,
                    locals,
                    self_type,
                    fresh_fns,
                    fresh_methods,
                );
            }
            Some(ElseBranch::Else(block)) => {
                self.collect_fresh_locals(
                    block,
                    locals,
                    self_type,
                    fresh_fns,
                    fresh_methods,
                );
            }
            None => {}
        }
    }

    /// Conservative receiver type for a path/local copy, `self`, field
    /// projection, index projection, array literal/repeat, call result,
    /// method-call result, payload extraction (`unwrap`/`unwrap_err`),
    /// parenthesized expression or struct literal (v0.5 M23C
    /// 99th/100th/101st/102nd/103rd/104th slices). Field projections resolve
    /// the base receiver type first and then look up the declared field type;
    /// index projections strip one array layer; calls look up the declared
    /// return type (and `some(payload)` infers `Option<Payload>`); method
    /// calls look up the declared return type first, then zero-argument
    /// `unwrap`/`unwrap_err` strip the payload from a known `Option`/`Result`
    /// receiver type or from a fresh temporary constructor payload expression.
    /// Unknown fields, generic type-parameter fields, unknown return types
    /// and unproven calls yield an empty name and stay unproven.
    fn expr_receiver_type_name(
        &self,
        expr: &Expr,
        var_types: &HashMap<String, String>,
    ) -> String {
        let raw = self.expr_receiver_type_name_inner(expr, var_types);
        self.resolve_receiver_alias_name(raw)
    }

    /// Resolve a top-level type alias name to its target receiver type
    /// spelling, following alias chains with a depth cap so cyclic aliases
    /// fail closed (`type Held = Inner;` -> `Inner`) (v0.5 M23C 114th slice).
    fn resolve_receiver_alias_name(&self, name: String) -> String {
        let mut current = name;
        for _ in 0..8 {
            let Some(target) = self.aliases.get(&current) else {
                return current;
            };
            let next = self.receiver_type_name_resolved(target, 0);
            if next.is_empty() || next == current {
                return current;
            }
            current = next;
        }
        current
    }

    /// Canonical receiver type name with top-level type aliases expanded
    /// through references, arrays, option sugar and alias chains (v0.5 M23C
    /// 114th slice).
    fn receiver_type_name_resolved(
        &self,
        ty: &TypeExpr,
        depth: usize,
    ) -> String {
        if depth > 8 {
            return String::new();
        }
        match &ty.kind {
            TypeExprKind::Ref { ty, .. } => {
                self.receiver_type_name_resolved(ty, depth + 1)
            }
            TypeExprKind::Array { elem, .. } => {
                let inner = self.receiver_type_name_resolved(elem, depth + 1);
                if inner.is_empty() {
                    String::new()
                } else {
                    format!("[{inner}]")
                }
            }
            TypeExprKind::Option(inner) => {
                let inner_name =
                    self.receiver_type_name_resolved(inner, depth + 1);
                if inner_name.is_empty() {
                    String::new()
                } else {
                    format!("Option<{inner_name}>")
                }
            }
            TypeExprKind::Path { path, args }
                if args.is_empty() && path.segments.len() == 1 =>
            {
                let name = &path.segments[0].name;
                if let Some(target) = self.aliases.get(name) {
                    return self.receiver_type_name_resolved(target, depth + 1);
                }
                receiver_type_name(ty)
            }
            _ => receiver_type_name(ty),
        }
    }

    /// Declared generic parameters of the struct/enum named by `base`
    /// (stripping instantiation arguments and module qualification)
    /// (v0.5 M23C 113th slice).
    fn receiver_type_generic_params(&self, base: &str) -> Vec<String> {
        let base_name = base_type_name(base);
        let short = base_name.rsplit("::").next().unwrap_or(base_name);
        if let Some(definition) =
            self.structs.get(short).or_else(|| self.structs.get(base_name))
        {
            return definition.generics.clone();
        }
        if let Some(definition) =
            self.enums.get(short).or_else(|| self.enums.get(base_name))
        {
            return definition.generics.clone();
        }
        Vec::new()
    }

    /// Substitute the declared generic parameters of `base` into a member
    /// type spelling (`Box<Inner>` + `T` -> `Inner`) (v0.5 M23C 113th
    /// slice). Unknown parameters or missing arguments keep the member
    /// spelling unchanged.
    fn substitute_receiver_type(&self, base: &str, member: &str) -> String {
        if member.is_empty() {
            return String::new();
        }
        let params = self.receiver_type_generic_params(base);
        if params.is_empty() {
            return member.to_string();
        }
        let args = type_name_generic_args(base);
        if args.is_empty() {
            return member.to_string();
        }
        substitute_type_name_params(member, &params, &args)
    }

    fn expr_receiver_type_name_inner(
        &self,
        expr: &Expr,
        var_types: &HashMap<String, String>,
    ) -> String {
        match &expr.kind {
            ExprKind::Paren(inner) => {
                self.expr_receiver_type_name(inner, var_types)
            }
            // `?` extracts the success-path payload type of a known
            // `Option`/`Result` operand or of a fresh `some`/`ok` constructor
            // (v0.5 M23C 109th slice).
            ExprKind::Try(inner) => {
                let base = self.expr_receiver_type_name(inner, var_types);
                if !base.is_empty() {
                    return option_result_payload_type_name(&base, "unwrap");
                }
                self.try_payload_receiver_type_name(inner, var_types)
            }
            // A unary reference receiver resolves its operand's receiver type
            // (v0.5 M23C 110th slice).
            ExprKind::Unary {
                op: UnaryOp::Ref { .. },
                operand,
            } => self.expr_receiver_type_name(operand, var_types),
            // Unary operators: `!` yields `Bool` and `-`/`+`/`~` keep their
            // operand's receiver type (v0.5 M23C 133rd slice).
            ExprKind::Unary {
                op: UnaryOp::Not,
                ..
            } => "Bool".to_string(),
            ExprKind::Unary {
                op: UnaryOp::Neg | UnaryOp::Pos | UnaryOp::BitNot,
                operand,
            } => self.expr_receiver_type_name(operand, var_types),
            // Binary operators: comparisons and logical operators yield
            // `Bool`; arithmetic, bitwise and string concatenation keep the
            // left operand's receiver type and fall back to the right one
            // (v0.5 M23C 134th slice).
            ExprKind::Binary { left, op, right } => match op {
                BinaryOp::Eq
                | BinaryOp::Ne
                | BinaryOp::Lt
                | BinaryOp::Le
                | BinaryOp::Gt
                | BinaryOp::Ge
                | BinaryOp::And
                | BinaryOp::Or => "Bool".to_string(),
                _ => {
                    let left_ty =
                        self.expr_receiver_type_name(left, var_types);
                    if !left_ty.is_empty() {
                        left_ty
                    } else {
                        self.expr_receiver_type_name(right, var_types)
                    }
                }
            },
            // A cast expression resolves its explicit target receiver type
            // (`(x as Int).to_string()`) (v0.5 M23C 135th slice).
            ExprKind::Cast { ty, .. } => receiver_type_name(ty),
            // Literal receivers keep their primitive type so method calls on
            // literals resolve (v0.5 M23C 135th slice).
            ExprKind::Int(_) => "Int".to_string(),
            ExprKind::Float(_) => "Float".to_string(),
            ExprKind::Str(_) => "String".to_string(),
            ExprKind::Char(_) => "Char".to_string(),
            ExprKind::Bool(_) => "Bool".to_string(),
            ExprKind::SelfExpr => var_types
                .get("self")
                .cloned()
                .unwrap_or_default(),
            ExprKind::Path(path) => {
                if path.segments.len() == 1 {
                    return var_types
                        .get(&path.segments[0].name)
                        .cloned()
                        .unwrap_or_default();
                }
                // Declared non-generic enum unit variant path
                // `Enum::Variant` yields the enum type (v0.5 M23C 111th
                // slice).
                if path.segments.len() >= 2 {
                    let qualifier =
                        path.segments[path.segments.len() - 2].name.as_str();
                    let variant =
                        path.segments[path.segments.len() - 1].name.as_str();
                    return self
                        .enum_unit_variant_type_name(qualifier, variant)
                        .unwrap_or_default();
                }
                String::new()
            }
            ExprKind::Field { receiver, field } => {
                let base = self.expr_receiver_type_name(receiver, var_types);
                if base.is_empty() {
                    return String::new();
                }
                let member = self
                    .field_type(&base, &field.name)
                    .map(receiver_type_name)
                    .unwrap_or_default();
                // Generic struct field types substitute the receiver's type
                // arguments (`Box<Inner>.value` -> `Inner`) (v0.5 M23C 113th
                // slice).
                self.substitute_receiver_type(&base, &member)
            }
            ExprKind::Index { target, .. } => {
                let base = self.expr_receiver_type_name(target, var_types);
                if base.is_empty() {
                    return String::new();
                }
                array_element_type_name(&base)
            }
            ExprKind::Array(items) => {
                let Some(first) = items.first() else {
                    return String::new();
                };
                let elem = self.expr_receiver_type_name(first, var_types);
                if elem.is_empty() {
                    String::new()
                } else {
                    format!("[{elem}]")
                }
            }
            ExprKind::ArrayRepeat { elem, .. } => {
                let elem_ty = self.expr_receiver_type_name(elem, var_types);
                if elem_ty.is_empty() {
                    String::new()
                } else {
                    format!("[{elem_ty}]")
                }
            }
            ExprKind::Call { callee, args } => {
                let ExprKind::Path(path) = &callee.kind else {
                    return String::new();
                };
                if path.segments.len() == 1 {
                    let name = path.segments[0].name.as_str();
                    if let Some(ret) = self.function_returns.get(name) {
                        let ret_name = receiver_type_name(ret);
                        // Generic free function return types substitute the
                        // inferred generic arguments (`wrap(inner)` ->
                        // `Box<Inner>`) (v0.5 M23C 118th slice).
                        return self.substitute_function_generics(
                            name,
                            args,
                            &ret_name,
                            var_types,
                        );
                    }
                    // Calls through a local or parameter function pointer
                    // (`fn()->Inner` spelling) resolve their declared return
                    // receiver type (`let f = fn(...) -> Inner; f(x).method()`)
                    // (v0.5 M23C 125th slice).
                    if let Some(var_ty) = var_types.get(name) {
                        if let Some(ret) = var_ty.strip_prefix("fn()->") {
                            if !ret.is_empty() {
                                return ret.to_string();
                            }
                        }
                    }
                    // `let o = some(payload);` infers `Option<Payload>` so a
                    // later `o.unwrap().method()` can resolve its receiver
                    // type (v0.5 M23C 104th slice).
                    if name == "some" && args.len() == 1 {
                        let payload =
                            self.expr_receiver_type_name(&args[0], var_types);
                        if !payload.is_empty() {
                            return format!("Option<{payload}>");
                        }
                    }
                    return String::new();
                }
                if path.segments.len() >= 2 {
                    let joined = path
                        .segments
                        .iter()
                        .map(|segment| segment.name.as_str())
                        .collect::<Vec<_>>()
                        .join("::");
                    if let Some(ret) = self.function_returns.get(&joined) {
                        return receiver_type_name(ret);
                    }
                    if let Some(ret) = self.method_returns.get(&joined) {
                        let ret_name = receiver_type_name(ret);
                        let qualifier = path.segments
                            [path.segments.len() - 2]
                            .name
                            .as_str();
                        let method_name = path
                            .segments
                            .last()
                            .map(|segment| segment.name.as_str())
                            .unwrap_or_default();
                        // Impl-level generic static method calls infer their
                        // impl generic arguments from direct parameter
                        // positions (`Box::wrap(inner)` -> `Box<Inner>`)
                        // (v0.5 M23C 120th slice).
                        if ret_name == "Self" {
                            let inferred = self
                                .impl_generic_call_receiver_type_name(
                                    qualifier,
                                    method_name,
                                    args,
                                    &ret_name,
                                    var_types,
                                );
                            if !inferred.is_empty() {
                                return self.substitute_method_generics(
                                    &joined,
                                    args,
                                    &inferred,
                                    var_types,
                                );
                            }
                            return qualifier.to_string();
                        }
                        let substituted = self
                            .substitute_receiver_type(qualifier, &ret_name);
                        let inferred = self
                            .impl_generic_call_receiver_type_name(
                                qualifier,
                                method_name,
                                args,
                                &substituted,
                                var_types,
                            );
                        if !inferred.is_empty() {
                            return self.substitute_method_generics(
                                &joined,
                                args,
                                &inferred,
                                var_types,
                            );
                        }
                        // Method-level generic return types substitute the
                        // inferred generic arguments (`Inner::make_box(y)` ->
                        // `Box<Inner>`) (v0.5 M23C 117th slice).
                        return self.substitute_method_generics(
                            &joined,
                            args,
                            &substituted,
                            var_types,
                        );
                    }
                    let qualifier =
                        path.segments[path.segments.len() - 2].name.as_str();
                    let last = path.segments[path.segments.len() - 1]
                        .name
                        .as_str();
                    if let Some(ret) =
                        self.method_return_type(qualifier, last)
                    {
                        let ret_name = receiver_type_name(ret);
                        if ret_name == "Self" {
                            let inferred = self
                                .impl_generic_call_receiver_type_name(
                                    qualifier,
                                    last,
                                    args,
                                    &ret_name,
                                    var_types,
                                );
                            if !inferred.is_empty() {
                                return self.substitute_method_generics(
                                    &format!("{qualifier}::{last}"),
                                    args,
                                    &inferred,
                                    var_types,
                                );
                            }
                            return qualifier.to_string();
                        }
                        let substituted = self
                            .substitute_receiver_type(qualifier, &ret_name);
                        let inferred = self
                            .impl_generic_call_receiver_type_name(
                                qualifier,
                                last,
                                args,
                                &substituted,
                                var_types,
                            );
                        if !inferred.is_empty() {
                            return self.substitute_method_generics(
                                &format!("{qualifier}::{last}"),
                                args,
                                &inferred,
                                var_types,
                            );
                        }
                        return self.substitute_method_generics(
                            &format!("{qualifier}::{last}"),
                            args,
                            &substituted,
                            var_types,
                        );
                    }
                    // Built-in `std::vec` calls whose first argument is an
                    // array receiver yield the element `Option`/array type
                    // (v0.5 M23C 115th slice).
                    if builtin_std_module(qualifier) == Some("vec") {
                        let vec_ty = self.vec_call_receiver_type_name(
                            last, args, var_types,
                        );
                        if !vec_ty.is_empty() {
                            return vec_ty;
                        }
                    }
                    // Built-in `std::string` byte helpers whose first argument
                    // is a string receiver yield `String`/`Int` (v0.5 M23C
                    // 132nd slice).
                    if builtin_std_module(qualifier) == Some("string") {
                        let string_ty = self
                            .string_call_receiver_type_name(
                                last, args, var_types,
                            );
                        if !string_ty.is_empty() {
                            return string_ty;
                        }
                    }
                    // Built-in `std::map` module calls whose first argument
                    // is a `Map<K, V>` receiver yield `Option<V>`/`[K]`/`Int`
                    // (v0.5 M23C 136th slice).
                    if builtin_std_module(qualifier) == Some("map") {
                        let receiver_ty = self
                            .first_arg_receiver_type_name(args, var_types);
                        let map_ty = map_call_receiver_result_type(
                            last,
                            args.len(),
                            &receiver_ty,
                        );
                        if !map_ty.is_empty() {
                            return map_ty;
                        }
                    }
                    // Built-in `std::path` module calls with a string
                    // receiver yield `String`/`Option<String>` (v0.5 M23C
                    // 137th slice).
                    if builtin_std_module(qualifier) == Some("path") {
                        let receiver_ty = self
                            .first_arg_receiver_type_name(args, var_types);
                        let path_ty = path_call_receiver_result_type(
                            last,
                            args.len(),
                            &receiver_ty,
                        );
                        if !path_ty.is_empty() {
                            return path_ty;
                        }
                    }
                    // Built-in `std::cli` module calls yield `[String]` and
                    // `Option<String>` (`env` requires a string receiver)
                    // (v0.5 M23C 137th slice).
                    if builtin_std_module(qualifier) == Some("cli") {
                        let receiver_ty = self
                            .first_arg_receiver_type_name(args, var_types);
                        let cli_ty = cli_call_receiver_result_type(
                            last,
                            args.len(),
                            &receiver_ty,
                        );
                        if !cli_ty.is_empty() {
                            return cli_ty;
                        }
                    }
                    // Built-in `std::fs` module calls with a string receiver
                    // yield `Bool`/`Result<String,Error>`/`Result<[String],
                    // Error>`/`Result<Unit,Error>` (v0.5 M23C 138th slice).
                    if builtin_std_module(qualifier) == Some("fs") {
                        let receiver_ty = self
                            .first_arg_receiver_type_name(args, var_types);
                        let fs_ty = fs_call_receiver_result_type(
                            last,
                            args.len(),
                            &receiver_ty,
                        );
                        if !fs_ty.is_empty() {
                            return fs_ty;
                        }
                    }
                    // Built-in `std::io` module calls yield
                    // `Result<String,Error>`/`Result<Int,Error>`/
                    // `Result<Unit,Error>` (v0.5 M23C 138th slice).
                    if builtin_std_module(qualifier) == Some("io") {
                        let io_ty =
                            io_call_receiver_result_type(last, args.len());
                        if !io_ty.is_empty() {
                            return io_ty;
                        }
                    }
                    // Built-in `std::process` module calls yield
                    // `Result<Output,Error>`/`Int`/`String`/`Unit` from the
                    // first-argument receiver type (v0.5 M23C 139th slice).
                    if builtin_std_module(qualifier) == Some("process") {
                        let receiver_ty = self
                            .first_arg_receiver_type_name(args, var_types);
                        let process_ty = process_call_receiver_result_type(
                            last,
                            args.len(),
                            &receiver_ty,
                        );
                        if !process_ty.is_empty() {
                            return process_ty;
                        }
                    }
                    // Built-in `std::json` module calls yield
                    // `Result<Json,Error>`/`String` from the first-argument
                    // receiver type (v0.5 M23C 140th slice).
                    if builtin_std_module(qualifier) == Some("json") {
                        let receiver_ty = self
                            .first_arg_receiver_type_name(args, var_types);
                        let json_ty = json_call_receiver_result_type(
                            last,
                            args.len(),
                            &receiver_ty,
                        );
                        if !json_ty.is_empty() {
                            return json_ty;
                        }
                    }
                    // Built-in `std::dynlib` module calls yield
                    // `Result<Module,Error>`/`Unit`/`Result<Int,Error>`/
                    // `Result<String,Error>`/`Result<Bool,Error>`/`String`
                    // from the first-argument receiver type (v0.5 M23C 141st
                    // slice).
                    if builtin_std_module(qualifier) == Some("dynlib") {
                        let receiver_ty = self
                            .first_arg_receiver_type_name(args, var_types);
                        let dynlib_ty = dynlib_call_receiver_result_type(
                            last,
                            args.len(),
                            &receiver_ty,
                        );
                        if !dynlib_ty.is_empty() {
                            return dynlib_ty;
                        }
                    }
                    // Declared non-generic enum variant constructor call
                    // `Enum::Variant(payload...)` yields the enum type (v0.5
                    // M23C 108th slice).
                    if let Some(enum_ty) =
                        self.enum_constructor_type_name(qualifier, last)
                    {
                        return enum_ty;
                    }
                    // Declared generic enum variant constructor calls infer
                    // their instantiation from direct payload arguments
                    // (`Opt::Full(x)` -> `Opt<Inner>`) (v0.5 M23C 116th
                    // slice).
                    return self
                        .generic_enum_constructor_type_name(
                            qualifier, last, args, var_types,
                        )
                        .unwrap_or_default();
                }
                String::new()
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => {
                let base = self.expr_receiver_type_name(receiver, var_types);
                if !base.is_empty() {
                    if let Some(ret) =
                        self.method_return_type(&base, &method.name)
                    {
                        let ret_name = receiver_type_name(ret);
                        // `-> Self` method returns resolve to the receiver's
                        // own type (v0.5 M23C 112th slice).
                        if ret_name == "Self" {
                            return base;
                        }
                        // Generic method return types substitute the
                        // receiver's type arguments (`Box<Inner>.inner()` ->
                        // `Inner`) (v0.5 M23C 113th slice).
                        let substituted = self
                            .substitute_receiver_type(&base, &ret_name);
                        // Method-level generic return types substitute the
                        // inferred generic arguments (`x.boxed(y)` ->
                        // `Box<Inner>`) (v0.5 M23C 117th slice).
                        return self.substitute_method_generics(
                            &format!("{base}::{}", method.name),
                            args,
                            &substituted,
                            var_types,
                        );
                    }
                }
                // Built-in array methods yield typed receivers: `get`/`pop`
                // return `Option<T>`, `slice` returns `[T]` (v0.5 M23C 115th
                // slice).
                let array_result = array_method_receiver_result_type(
                    &base,
                    &method.name,
                    args.len(),
                );
                if !array_result.is_empty() {
                    return array_result;
                }
                // Built-in `Option<T>` methods yield typed receivers:
                // `unwrap_or` returns `T`, `ok_or` returns `Result<T, E>`
                // (v0.5 M23C 123rd slice).
                let option_result = self
                    .option_result_method_receiver_type_name(
                        &base,
                        &method.name,
                        args,
                        var_types,
                    );
                if !option_result.is_empty() {
                    return option_result;
                }
                // Built-in `String` methods yield typed receivers (`len` ->
                // `Int`, `parse_int` -> `Option<Int>`, `chars`/`split` ->
                // `[String]`, v0.5 M23C 128th slice).
                let string_result = string_method_receiver_result_type(
                    &base,
                    &method.name,
                    args.len(),
                );
                if !string_result.is_empty() {
                    return string_result;
                }
                // Built-in `Map<K, V>` methods yield typed receivers:
                // `get` -> `Option<V>`, `keys` -> `[K]`, `len` -> `Int`
                // (v0.5 M23C 131st slice).
                let map_result = map_method_receiver_result_type(
                    &base,
                    &method.name,
                    args.len(),
                );
                if !map_result.is_empty() {
                    return map_result;
                }
                // Primitive scalar methods yield typed receivers: the
                // supported `to_string()` returns `String` (v0.5 M23C 130th
                // slice).
                let primitive_result = primitive_method_receiver_result_type(
                    &base,
                    &method.name,
                    args.len(),
                );
                if !primitive_result.is_empty() {
                    return primitive_result;
                }
                // Zero-argument `unwrap`/`unwrap_err` yield the payload type
                // of a known `Option`/`Result` receiver type or of a fresh
                // temporary constructor payload expression (v0.5 M23C
                // 103rd/104th slices).
                if args.is_empty()
                    && matches!(method.name.as_str(), "unwrap" | "unwrap_err")
                {
                    let payload_ty =
                        option_result_payload_type_name(&base, &method.name);
                    if !payload_ty.is_empty() {
                        return payload_ty;
                    }
                    if base.is_empty() {
                        if let Some(payload) = self.fresh_constructor_arg(receiver)
                        {
                            return self.expr_receiver_type_name(
                                payload, var_types,
                            );
                        }
                    }
                }
                String::new()
            }
            ExprKind::StructLiteral { ty, fields } => {
                self.struct_literal_receiver_type_name(ty, fields, var_types)
            }
            // A lambda expression carries its declared return receiver type
            // in the `fn()->{Ret}` spelling so local function-pointer
            // variables resolve call results (v0.5 M23C 125th slice).
            ExprKind::Lambda { ret, .. } => {
                let ret_name = receiver_type_name(ret);
                if ret_name.is_empty() {
                    String::new()
                } else {
                    format!("fn()->{ret_name}")
                }
            }
            _ => String::new(),
        }
    }

    /// Payload receiver type of a fresh `?` operand whose type spelling is not
    /// available directly: parenthesized forms recurse, and success-path
    /// constructors `some(payload)`/`ok(payload)` yield the payload's receiver
    /// type. `err` operands take the error path and stay unproven (v0.5 M23C
    /// 109th slice).
    fn try_payload_receiver_type_name(
        &self,
        inner: &Expr,
        var_types: &HashMap<String, String>,
    ) -> String {
        match &inner.kind {
            ExprKind::Paren(paren_inner) => {
                let base = self.expr_receiver_type_name(paren_inner, var_types);
                if !base.is_empty() {
                    return option_result_payload_type_name(&base, "unwrap");
                }
                self.try_payload_receiver_type_name(paren_inner, var_types)
            }
            ExprKind::Call { callee, args } if args.len() == 1 => {
                let ExprKind::Path(path) = &callee.kind else {
                    return String::new();
                };
                if path.segments.len() == 1
                    && matches!(path.segments[0].name.as_str(), "some" | "ok")
                {
                    return self.expr_receiver_type_name(&args[0], var_types);
                }
                String::new()
            }
            _ => String::new(),
        }
    }

    /// Declared return type of `ty_name::method`. Exact concrete/generic
    /// method keys keep precedence; impl-level generic blocks fall back to
    /// their base type name key (v0.5 M23C 102nd slice).
    fn method_return_type(
        &self,
        ty_name: &str,
        method: &str,
    ) -> Option<&TypeExpr> {
        let exact = format!("{ty_name}::{method}");
        if let Some(ret) = self.method_returns.get(&exact) {
            return Some(ret);
        }
        if self.methods.contains_key(&exact)
            || self.generic_methods.contains_key(&exact)
        {
            return None;
        }
        let base = base_type_name(ty_name);
        if base == ty_name {
            return None;
        }
        self.method_returns.get(&format!("{base}::{method}"))
    }

    /// True when a direct `return` expression is a single-segment `Path`
    /// naming a proven fresh local binding. Paren forms stay excluded because
    /// the lowering `skip_slot` transfer only matches the raw path
    /// (v0.5 M23C 98th slice).
    fn fresh_direct_local_return(
        &self,
        expr: &Expr,
        locals: &FreshLocals,
    ) -> bool {
        let ExprKind::Path(path) = &expr.kind else {
            return false;
        };
        if path.segments.len() != 1 {
            return false;
        }
        let name = &path.segments[0].name;
        locals.fresh.contains(name) && !locals.tainted.contains(name)
    }

    /// Payload binding types of a `match` pattern against a known receiver
    /// type spelling: `Option<T>` `some` -> `[T]`, `Result<T, E>` `ok`/`err`
    /// -> `[T]`/`[E]`, and declared non-generic enum variants mapped from
    /// their declared payload types; unit variants yield an empty list.
    /// Unknown spellings, built-in mismatches and generic enums yield `None`
    /// and stay unproven (v0.5 M23C 106th slice).
    fn pattern_variant_payload_types(
        &self,
        ty_name: &str,
        variant: &str,
    ) -> Option<Vec<String>> {
        let trimmed = ty_name.trim();
        if trimmed.is_empty() {
            return None;
        }
        if matches!(variant, "some" | "ok" | "err" | "none") {
            let open = trimmed.find('<')?;
            if !trimmed.ends_with('>') || open + 1 >= trimmed.len() {
                return None;
            }
            let base = trimmed[..open].trim();
            let body = &trimmed[open + 1..trimmed.len() - 1];
            let args = split_top_level_generic_args(body);
            return match (base, variant) {
                ("Option", "some") if args.len() == 1 => {
                    Some(vec![args[0].to_string()])
                }
                ("Option", "none") if args.len() == 1 => Some(Vec::new()),
                ("Result", "ok") if args.len() == 2 => {
                    Some(vec![args[0].to_string()])
                }
                ("Result", "err") if args.len() == 2 => {
                    Some(vec![args[1].to_string()])
                }
                _ => None,
            };
        }
        // Declared generic enums substitute their type arguments into the
        // matched variant's declared payload types (`Opt<Inner>` `Full(T)` ->
        // `Inner`) (v0.5 M23C 113th slice).
        let has_args = trimmed.contains('<');
        let base = base_type_name(trimmed);
        let base = base.rsplit("::").next().unwrap_or(base);
        let definition = self.enums.get(base)?;
        let args = if has_args {
            type_name_generic_args(trimmed)
        } else {
            Vec::new()
        };
        if !definition.generics.is_empty()
            && args.len() != definition.generics.len()
        {
            return None;
        }
        if definition.generics.is_empty() && has_args {
            return None;
        }
        let (_, payload) =
            definition.variants.iter().find(|(name, _)| name == variant)?;
        if definition.generics.is_empty() {
            Some(payload.iter().map(receiver_type_name).collect())
        } else {
            Some(
                payload
                    .iter()
                    .map(|ty| {
                        let raw = receiver_type_name(ty);
                        substitute_type_name_params(
                            &raw,
                            &definition.generics,
                            &args,
                        )
                    })
                    .collect(),
            )
        }
    }

    /// Record conservative receiver types for a `match` pattern against the
    /// scrutinee's known type: recursive variant payload bindings plus bare
    /// identifier value-binding patterns (v0.5 M23C 106th slice). Constructor
    /// names and unit variants bind nothing; unknown expected types and
    /// conflicting names stay unproven.
    fn bind_pattern_types(
        &self,
        pattern: &Pattern,
        expected: &str,
        locals: &mut FreshLocals,
    ) {
        match &pattern.kind {
            PatternKind::Variant { name, args } => {
                let variant = name.name.as_str();
                if let Some(payloads) =
                    self.pattern_variant_payload_types(expected, variant)
                {
                    if let Some(pats) = args {
                        for (pat, ty) in pats.iter().zip(payloads.iter()) {
                            if !ty.is_empty() {
                                self.bind_pattern_types(pat, ty, locals);
                            }
                        }
                    }
                    return;
                }
                if args.is_none()
                    && !matches!(variant, "some" | "ok" | "err" | "none")
                {
                    record_fresh_local_type(locals, variant, expected);
                }
            }
            _ => {}
        }
    }

    /// Whether a fresh-returning method call on a known receiver type joins
    /// the proof (v0.5 M23C 99th/100th/101st/102nd slices). Receivers may be
    /// locals, parameters, `self`, field projections (`self.inner`,
    /// `holder.inner`, chained fields), index projections (`xs[i]`, nested
    /// indices), array literals/repeats, call/method-call results with known
    /// declared return types, parenthesized forms or struct literals.
    fn fresh_return_receiver_method(
        &self,
        expr: &Expr,
        var_types: &HashMap<String, String>,
        fresh_methods: &HashSet<String>,
    ) -> bool {
        match &expr.kind {
            ExprKind::Paren(inner) => self.fresh_return_receiver_method(
                inner,
                var_types,
                fresh_methods,
            ),
            ExprKind::MethodCall {
                receiver,
                method,
                ..
            } => {
                let ty_name =
                    self.expr_receiver_type_name(receiver, var_types);
                if ty_name.is_empty() {
                    return false;
                }
                self.fresh_method_key_proven(
                    &ty_name,
                    &method.name,
                    fresh_methods,
                )
            }
            _ => false,
        }
    }

    /// True when `ty_name::method` resolves to a proven fresh method:
    /// concrete/generic method declarations keep precedence, and impl-level
    /// generic block methods fall back to the base type key
    /// (v0.5 M23C 97th/99th slices).
    fn fresh_method_key_proven(
        &self,
        ty_name: &str,
        method: &str,
        fresh_methods: &HashSet<String>,
    ) -> bool {
        let exact = format!("{ty_name}::{method}");
        if self.methods.contains_key(&exact)
            || self.generic_methods.contains_key(&exact)
        {
            return fresh_methods.contains(&exact);
        }
        if fresh_methods.contains(&exact) {
            return true;
        }
        let base = base_type_name(ty_name);
        if base == ty_name {
            return false;
        }
        fresh_methods.contains(&format!("{base}::{method}"))
    }

    /// Single argument of a fresh temporary `Option`/`Result` constructor call
    /// (`some`/`ok`/`err` or a declared enum variant), including parenthesized
    /// forms (v0.5 M23C 94th slice). Used by the fresh-return proof so payload
    /// extraction expressions inspect the in-progress fresh sets.
    fn fresh_constructor_arg<'b>(&self, expr: &'b Expr) -> Option<&'b Expr> {
        match &expr.kind {
            ExprKind::Paren(inner) => self.fresh_constructor_arg(inner),
            ExprKind::Call { callee, args } if args.len() == 1 => {
                let ExprKind::Path(path) = &callee.kind else {
                    return None;
                };
                if path.segments.len() == 1 {
                    if matches!(
                        path.segments[0].name.as_str(),
                        "some" | "ok" | "err"
                    ) {
                        return Some(&args[0]);
                    }
                    return None;
                }
                if path.segments.len() >= 2 {
                    let enum_name =
                        path.segments[path.segments.len() - 2].name.clone();
                    let variant =
                        path.segments.last().map(|ident| ident.name.clone());
                    if variant
                        .map(|variant| {
                            self.enum_tag(&enum_name, &variant).is_some()
                        })
                        .unwrap_or(false)
                    {
                        return Some(&args[0]);
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// Whether one return expression is a proven fresh object constructor or
    /// fresh-returning call (v0.5 M23C 92nd/93rd/94th/96th slices). Paths,
    /// fields, indexes and other aliasing expressions stay conservative. Also
    /// reused for `?` operands: a proven fresh operand transfers its fresh enum
    /// block to the caller on the error path. A payload extraction from a fresh
    /// temporary constructor transfers the payload object when that payload is
    /// itself proven fresh. Generic free functions and method-level generic
    /// methods share the same proof sets (96th slice).
    fn fresh_return_expr(
        &self,
        expr: &Expr,
        self_type: Option<&str>,
        fresh_fns: &HashSet<String>,
        fresh_methods: &HashSet<String>,
    ) -> bool {
        match &expr.kind {
            ExprKind::StructLiteral { .. } | ExprKind::None => true,
            ExprKind::Path(path) => {
                if path.segments.len() < 2 {
                    return false;
                }
                let enum_name =
                    path.segments[path.segments.len() - 2].name.clone();
                let variant =
                    path.segments.last().map(|ident| ident.name.clone());
                variant
                    .map(|variant| {
                        self.enum_tag(&enum_name, &variant).is_some()
                    })
                    .unwrap_or(false)
            }
            ExprKind::Call { callee, .. } => {
                let ExprKind::Path(path) = &callee.kind else {
                    return false;
                };
                if path.segments.len() == 1 {
                    let name = path.segments[0].name.as_str();
                    if matches!(name, "some" | "ok" | "err") {
                        return true;
                    }
                    return self.functions.contains_key(name)
                        && fresh_fns.contains(name);
                }
                if path.segments.len() >= 2 {
                    let enum_name =
                        path.segments[path.segments.len() - 2].name.clone();
                    let variant =
                        path.segments.last().map(|ident| ident.name.clone());
                    if variant
                        .map(|variant| {
                            self.enum_tag(&enum_name, &variant).is_some()
                        })
                        .unwrap_or(false)
                    {
                        return true;
                    }
                    let joined = path
                        .segments
                        .iter()
                        .map(|segment| segment.name.as_str())
                        .collect::<Vec<_>>()
                        .join("::");
                    if self.methods.contains_key(&joined)
                        || self.generic_methods.contains_key(&joined)
                    {
                        return fresh_methods.contains(&joined);
                    }
                    let last = path
                        .segments
                        .last()
                        .map(|segment| segment.name.as_str())
                        .unwrap_or_default();
                    let qualifier =
                        path.segments[path.segments.len() - 2].name.as_str();
                    if self
                        .impl_generic_methods
                        .get(qualifier)
                        .map(|defs| {
                            defs.iter().any(|def| {
                                def.method.name.name == last
                            })
                        })
                        .unwrap_or(false)
                    {
                        return fresh_methods
                            .contains(&format!("{qualifier}::{last}"));
                    }
                    return self.functions.contains_key(last)
                        && fresh_fns.contains(last);
                }
                false
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => {
                if args.is_empty()
                    && matches!(method.name.as_str(), "unwrap" | "unwrap_err")
                {
                    if let Some(payload) = self.fresh_constructor_arg(receiver) {
                        if self.fresh_return_expr(
                            payload,
                            self_type,
                            fresh_fns,
                            fresh_methods,
                        ) {
                            return true;
                        }
                    }
                }
                if matches!(&receiver.kind, ExprKind::SelfExpr) {
                    if let Some(self_type) = self_type {
                        return fresh_methods
                            .contains(&format!("{self_type}::{}", method.name));
                    }
                }
                false
            }
            ExprKind::Try(inner) => {
                if let Some(payload) = self.fresh_constructor_arg(inner) {
                    return self.fresh_return_expr(
                        payload,
                        self_type,
                        fresh_fns,
                        fresh_methods,
                    );
                }
                false
            }
            ExprKind::Paren(inner) => {
                self.fresh_return_expr(inner, self_type, fresh_fns, fresh_methods)
            }
            _ => false,
        }
    }

    /// Look up a struct declaration by canonical type name, stripping both
    /// module qualification and instantiated type arguments (`Box<i64>` ->
    /// `Box`) (v0.5 M23C 34th slice).
    fn struct_def(&self, type_name: &str) -> Option<&StructDef> {
        let base = base_type_name(type_name);
        let base = base.rsplit("::").next().unwrap_or(base);
        self.structs
            .get(base)
            .or_else(|| self.structs.get(type_name))
    }

    /// Stable slot offset for a struct field (uniform 8-byte slots in M18; the
    /// ABI table in M19 replaces this with the target layout).
    fn field_offset(&self, type_name: &str, field: &str) -> Option<i64> {
        let definition = self.struct_def(type_name)?;
        let index = definition
            .fields
            .iter()
            .position(|(name, _, _)| name == field)?;
        Some((index as i64) * 8)
    }

    /// Declared non-generic user enum type of an `Enum::Variant` constructor
    /// call. Built-in `Option`/`Result`, generic enums and unknown variants
    /// yield `None` and stay unproven (v0.5 M23C 108th slice).
    fn enum_constructor_type_name(
        &self,
        qualifier: &str,
        variant: &str,
    ) -> Option<String> {
        let base = base_type_name(qualifier);
        let base = base.rsplit("::").next().unwrap_or(base);
        if matches!(base, "Option" | "Result") {
            return None;
        }
        let definition = self.enums.get(base)?;
        if !definition.generics.is_empty() {
            return None;
        }
        if definition.variants.iter().any(|(name, _)| name == variant) {
            Some(base.to_string())
        } else {
            None
        }
    }

    /// Declared generic user enum inferred from a variant constructor call
    /// `Enum::Variant(payload...)` when every generic payload position binds
    /// against an argument receiver type and all generic parameters are
    /// bound (`Opt::Full(x)` -> `Opt<Inner>`, composite payload patterns
    /// `Wrapped::Full(Box { value: x })`, `WrapOpt::SomeOpt(some(x))`,
    /// `[T]` payloads) (v0.5 M23C 116th/124th slices). Concrete payloads
    /// without generic parameters are ignored; unknown argument types,
    /// conflicting bindings and mismatched shapes fail closed.
    fn generic_enum_constructor_type_name(
        &self,
        qualifier: &str,
        variant: &str,
        args: &[Expr],
        var_types: &HashMap<String, String>,
    ) -> Option<String> {
        let base = base_type_name(qualifier);
        let base = base.rsplit("::").next().unwrap_or(base);
        if matches!(base, "Option" | "Result") {
            return None;
        }
        let definition = self.enums.get(base)?;
        if definition.generics.is_empty() {
            return None;
        }
        let (_, payload) =
            definition.variants.iter().find(|(name, _)| name == variant)?;
        if payload.len() != args.len() {
            return None;
        }
        let mut bound: Vec<Option<String>> =
            vec![None; definition.generics.len()];
        for (payload_ty, arg) in payload.iter().zip(args) {
            let declared = receiver_type_name(payload_ty);
            // Composite generic payload patterns (`Box<T>`, `Option<T>`,
            // `[T]`) bind recursively against the argument receiver type
            // (v0.5 M23C 124th slice).
            if !type_name_mentions_generic(&declared, &definition.generics) {
                continue;
            }
            let arg_ty = self.expr_receiver_type_name(arg, var_types);
            if arg_ty.is_empty()
                || !bind_pattern_generic_args(
                    &declared,
                    &arg_ty,
                    &definition.generics,
                    &mut bound,
                )
            {
                return None;
            }
        }
        let mut spelled = Vec::with_capacity(bound.len());
        for entry in bound {
            let ty = entry?;
            spelled.push(mir_type_spelling(&ty));
        }
        Some(format!("{base}<{}>", spelled.join(",")))
    }

    /// Receiver type of a `vec::{get,pop,slice}` module-qualified call whose
    /// first argument is an array receiver (v0.5 M23C 115th slice).
    fn vec_call_receiver_type_name(
        &self,
        function: &str,
        args: &[Expr],
        var_types: &HashMap<String, String>,
    ) -> String {
        let Some(receiver) = args.first() else {
            return String::new();
        };
        let receiver_ty = self.expr_receiver_type_name(receiver, var_types);
        vec_call_receiver_result_type(function, args.len(), &receiver_ty)
    }

    /// Receiver type of built-in `Option`/`Result` methods returning typed
    /// receivers: `Option<T>.unwrap_or(default)` yields `T`,
    /// `Option<T>.ok_or(err)` yields `Result<T, E>` when the error argument's
    /// receiver type is known (v0.5 M23C 123rd slice); boolean predicates
    /// `Option.is_some`/`is_none` and `Result.is_ok`/`is_err` yield `Bool`
    /// (v0.5 M23C 130th slice).
    fn option_result_method_receiver_type_name(
        &self,
        base: &str,
        method: &str,
        args: &[Expr],
        var_types: &HashMap<String, String>,
    ) -> String {
        let trimmed = base.trim();
        let base_name = base_type_name(trimmed);
        let type_args = type_name_generic_args(trimmed);
        match base_name {
            "Option" if type_args.len() == 1 => match (method, args.len()) {
                ("unwrap_or", 1) => type_args[0].trim().to_string(),
                ("ok_or", 1) => {
                    let err_ty =
                        self.expr_receiver_type_name(&args[0], var_types);
                    if err_ty.is_empty() {
                        String::new()
                    } else {
                        format!("Result<{},{}>", type_args[0].trim(), err_ty)
                    }
                }
                ("is_some", 0) | ("is_none", 0) => "Bool".to_string(),
                _ => String::new(),
            },
            "Result" if type_args.len() == 2 => match (method, args.len()) {
                ("is_ok", 0) | ("is_err", 0) => "Bool".to_string(),
                _ => String::new(),
            },
            _ => String::new(),
        }
    }

    /// Receiver type of `std::string::{byte_slice,byte_find,byte_at}`
    /// module-qualified calls whose first argument is a string receiver
    /// (v0.5 M23C 132nd slice).
    fn string_call_receiver_type_name(
        &self,
        function: &str,
        args: &[Expr],
        var_types: &HashMap<String, String>,
    ) -> String {
        let Some(receiver) = args.first() else {
            return String::new();
        };
        let receiver_ty = self.expr_receiver_type_name(receiver, var_types);
        string_call_receiver_result_type(function, args.len(), &receiver_ty)
    }

    /// Receiver type of the first argument of a module-qualified call, or an
    /// empty spelling when the call has no arguments (v0.5 M23C 136th/137th/
    /// 138th slices).
    fn first_arg_receiver_type_name(
        &self,
        args: &[Expr],
        var_types: &HashMap<String, String>,
    ) -> String {
        let Some(receiver) = args.first() else {
            return String::new();
        };
        self.expr_receiver_type_name(receiver, var_types)
    }

    /// Resolve the method-level generic declaration for key `Type::method`:
    /// concrete/generic impl methods keep precedence, and methods declared in
    /// impl-level generic blocks fall back by their base type name
    /// (`Box<Inner>::boxed` -> `Box::boxed`) (v0.5 M23C 123rd slice).
    fn generic_method_decl(&self, key: &str) -> Option<&FnDecl> {
        if let Some((_, decl)) = self.generic_methods.get(key) {
            return Some(decl);
        }
        let (ty_part, method) = key.rsplit_once("::")?;
        let base = base_type_name(ty_part);
        let base = base.rsplit("::").next().unwrap_or(base);
        self.impl_generic_methods
            .get(base)?
            .iter()
            .map(|definition| &definition.method)
            .find(|decl| decl.name.name == method && decl.generics.is_some())
    }

    /// Infer method-level generic arguments from direct and composite
    /// parameter positions
    /// (`fn boxed<T>(self: &Inner, x: T)` called with `y`) using each
    /// argument's receiver type. Unknown argument types, mismatched arity and
    /// conflicting bindings fail closed (v0.5 M23C 117th/123rd slices).
    fn infer_method_generic_args(
        &self,
        key: &str,
        args: &[Expr],
        var_types: &HashMap<String, String>,
    ) -> Option<Vec<String>> {
        let decl = self.generic_method_decl(key)?;
        let generics = decl.generics.as_ref()?;
        let params: Vec<String> = generics
            .params
            .iter()
            .map(|param| param.name.name.clone())
            .collect();
        if params.is_empty() {
            return Some(Vec::new());
        }
        let mut bound: Vec<Option<String>> = vec![None; params.len()];
        let mut arg_index = 0usize;
        for param in &decl.params {
            if param.name.name == "self" {
                continue;
            }
            let arg = args.get(arg_index)?;
            arg_index += 1;
            let Some(ty) = &param.ty else {
                continue;
            };
            let declared = receiver_type_name(ty);
            // Composite generic parameter patterns (`Box<T>`, `Option<T>`,
            // `[T]`) bind recursively against the argument receiver type
            // (v0.5 M23C 121st slice).
            if !type_name_mentions_generic(&declared, &params) {
                continue;
            }
            let arg_ty = self.expr_receiver_type_name(arg, var_types);
            if arg_ty.is_empty()
                || !bind_pattern_generic_args(
                    &declared, &arg_ty, &params, &mut bound,
                )
            {
                return None;
            }
        }
        if arg_index != args.len() {
            return None;
        }
        let mut inferred = Vec::with_capacity(params.len());
        for entry in bound {
            inferred.push(entry?);
        }
        Some(inferred)
    }

    /// Substitute method-level generic parameters into a method return type
    /// spelling using argument receiver types (`x.boxed(y)` -> `Box<Inner>`)
    /// (v0.5 M23C 117th slice). Falls back to the input spelling when the
    /// generic parameters cannot all be inferred.
    fn substitute_method_generics(
        &self,
        key: &str,
        args: &[Expr],
        ty_name: &str,
        var_types: &HashMap<String, String>,
    ) -> String {
        if ty_name.is_empty() {
            return String::new();
        }
        let Some(inferred) =
            self.infer_method_generic_args(key, args, var_types)
        else {
            return ty_name.to_string();
        };
        let Some(decl) = self.generic_method_decl(key) else {
            return ty_name.to_string();
        };
        let Some(generics) = &decl.generics else {
            return ty_name.to_string();
        };
        let params: Vec<String> = generics
            .params
            .iter()
            .map(|param| param.name.name.clone())
            .collect();
        if params.is_empty() || params.len() != inferred.len() {
            return ty_name.to_string();
        }
        let spelled: Vec<String> = inferred
            .iter()
            .map(|ty| mir_type_spelling(ty))
            .collect();
        substitute_type_name_params(ty_name, &params, &spelled)
    }

    /// Infer type arguments of a generic free function from direct parameter
    /// positions (`fn wrap<T>(x: T)` called with `inner`) using each
    /// argument's receiver type. Unknown argument types, mismatched arity and
    /// conflicting bindings fail closed (v0.5 M23C 118th slice).
    fn infer_function_generic_args(
        &self,
        name: &str,
        args: &[Expr],
        var_types: &HashMap<String, String>,
    ) -> Option<Vec<String>> {
        let decl = self.generic_functions.get(name)?;
        let generics = decl.generics.as_ref()?;
        let params: Vec<String> = generics
            .params
            .iter()
            .map(|param| param.name.name.clone())
            .collect();
        if params.is_empty() {
            return Some(Vec::new());
        }
        if args.len() != decl.params.len() {
            return None;
        }
        let mut bound: Vec<Option<String>> = vec![None; params.len()];
        for (param, arg) in decl.params.iter().zip(args) {
            let Some(ty) = &param.ty else {
                continue;
            };
            let declared = receiver_type_name(ty);
            // Composite generic parameter patterns (`Box<T>`, `Option<T>`,
            // `[T]`) bind recursively against the argument receiver type
            // (v0.5 M23C 121st slice).
            if !type_name_mentions_generic(&declared, &params) {
                continue;
            }
            let arg_ty = self.expr_receiver_type_name(arg, var_types);
            if arg_ty.is_empty()
                || !bind_pattern_generic_args(
                    &declared, &arg_ty, &params, &mut bound,
                )
            {
                return None;
            }
        }
        let mut inferred = Vec::with_capacity(params.len());
        for entry in bound {
            inferred.push(entry?);
        }
        Some(inferred)
    }

    /// Substitute generic free function type parameters into a return type
    /// spelling using argument receiver types (`wrap(inner)` -> `Box<Inner>`)
    /// (v0.5 M23C 118th slice). Falls back to the input spelling when the
    /// generic parameters cannot all be inferred.
    fn substitute_function_generics(
        &self,
        name: &str,
        args: &[Expr],
        ty_name: &str,
        var_types: &HashMap<String, String>,
    ) -> String {
        if ty_name.is_empty() {
            return String::new();
        }
        let Some(inferred) =
            self.infer_function_generic_args(name, args, var_types)
        else {
            return ty_name.to_string();
        };
        let Some(decl) = self.generic_functions.get(name) else {
            return ty_name.to_string();
        };
        let Some(generics) = &decl.generics else {
            return ty_name.to_string();
        };
        let params: Vec<String> = generics
            .params
            .iter()
            .map(|param| param.name.name.clone())
            .collect();
        if params.is_empty() || params.len() != inferred.len() {
            return ty_name.to_string();
        }
        let spelled: Vec<String> = inferred
            .iter()
            .map(|ty| mir_type_spelling(ty))
            .collect();
        substitute_type_name_params(ty_name, &params, &spelled)
    }

    /// Receiver type of a struct literal: non-generic/unknown structs yield
    /// the last path segment name as before, while generic struct literals
    /// infer their instantiation from field initializer receiver types at
    /// direct generic-parameter field positions (`Box { value: inner }` ->
    /// `Box<Inner>`) and fall back to the base name when inference fails
    /// (v0.5 M23C 119th slice).
    fn struct_literal_receiver_type_name(
        &self,
        ty: &Path,
        fields: &[FieldInit],
        var_types: &HashMap<String, String>,
    ) -> String {
        let Some(last) = ty.segments.last() else {
            return String::new();
        };
        let base = last.name.as_str();
        let Some(definition) = self.structs.get(base) else {
            return base.to_string();
        };
        if definition.generics.is_empty() {
            return base.to_string();
        }
        let mut bound: Vec<Option<String>> =
            vec![None; definition.generics.len()];
        for (field_name, field_ty, _) in &definition.fields {
            let declared = receiver_type_name(field_ty);
            // Composite generic parameter field types (`Box<T>`, `[T]`) bind
            // recursively against the initializer receiver type (v0.5 M23C
            // 122nd slice).
            if !type_name_mentions_generic(
                &declared,
                &definition.generics,
            ) {
                continue;
            }
            let Some(init) = fields
                .iter()
                .find(|init| &init.name.name == field_name)
            else {
                return base.to_string();
            };
            let arg_ty =
                self.expr_receiver_type_name(&init.value, var_types);
            if arg_ty.is_empty()
                || !bind_pattern_generic_args(
                    &declared,
                    &arg_ty,
                    &definition.generics,
                    &mut bound,
                )
            {
                return base.to_string();
            }
        }
        let mut spelled = Vec::with_capacity(bound.len());
        for entry in bound {
            let Some(arg_ty) = entry else {
                return base.to_string();
            };
            spelled.push(mir_type_spelling(&arg_ty));
        }
        format!("{base}<{}>", spelled.join(","))
    }

    /// Receiver type of a static call `Type::method(args)` whose method
    /// belongs to an impl-level generic block (`impl<T> Box<T>`), inferring
    /// the impl generic arguments from direct parameter positions
    /// (`Box::wrap(inner)` -> `Box<Inner>`) (v0.5 M23C 120th slice). Returns an
    /// empty name when the call is not a static impl-level generic method or
    /// inference fails so callers keep the previous spelling.
    fn impl_generic_call_receiver_type_name(
        &self,
        qualifier: &str,
        method: &str,
        args: &[Expr],
        ty_name: &str,
        var_types: &HashMap<String, String>,
    ) -> String {
        if ty_name.is_empty() {
            return String::new();
        }
        let base = base_type_name(qualifier);
        let base = base.rsplit("::").next().unwrap_or(base);
        let Some(definitions) = self.impl_generic_methods.get(base) else {
            return String::new();
        };
        let Some(definition) = definitions
            .iter()
            .find(|definition| definition.method.name.name == method)
        else {
            return String::new();
        };
        if definition
            .method
            .params
            .iter()
            .any(|param| param.name.name == "self")
        {
            return String::new();
        }
        let params = &definition.impl_generics;
        if params.is_empty() || definition.method.params.len() != args.len()
        {
            return String::new();
        }
        let mut bound: Vec<Option<String>> = vec![None; params.len()];
        for (param, arg) in definition.method.params.iter().zip(args) {
            let Some(ty) = &param.ty else {
                continue;
            };
            let declared = receiver_type_name(ty);
            // Composite impl generic parameter patterns bind recursively
            // against the argument receiver type (v0.5 M23C 122nd slice).
            if !type_name_mentions_generic(&declared, params) {
                continue;
            }
            let arg_ty = self.expr_receiver_type_name(arg, var_types);
            if arg_ty.is_empty()
                || !bind_pattern_generic_args(
                    &declared, &arg_ty, params, &mut bound,
                )
            {
                return String::new();
            }
        }
        let mut spelled = Vec::with_capacity(params.len());
        for entry in bound {
            let Some(arg_ty) = entry else {
                return String::new();
            };
            spelled.push(mir_type_spelling(&arg_ty));
        }
        if ty_name == "Self" {
            return format!("{base}<{}>", spelled.join(","));
        }
        substitute_type_name_params(ty_name, params, &spelled)
    }

    /// Declared non-generic user enum type of an `Enum::Variant` unit variant
    /// path (no payload). Built-in `Option`/`Result`, generic enums, unknown
    /// variants and payload variants yield `None` and stay unproven (v0.5
    /// M23C 111th slice).
    fn enum_unit_variant_type_name(
        &self,
        qualifier: &str,
        variant: &str,
    ) -> Option<String> {
        let base = base_type_name(qualifier);
        let base = base.rsplit("::").next().unwrap_or(base);
        if matches!(base, "Option" | "Result") {
            return None;
        }
        let definition = self.enums.get(base)?;
        if !definition.generics.is_empty() {
            return None;
        }
        let (_, payload) =
            definition.variants.iter().find(|(name, _)| name == variant)?;
        if payload.is_empty() {
            Some(base.to_string())
        } else {
            None
        }
    }

    fn field_type(&self, type_name: &str, field: &str) -> Option<&TypeExpr> {
        self.struct_def(type_name)?
            .fields
            .iter()
            .find(|(name, _, _)| name == field)
            .map(|(_, ty, _)| ty)
    }

    fn enum_tag(&self, enum_name: &str, variant: &str) -> Option<u32> {
        let base = base_type_name(enum_name);
        if let Some(definition) = self.enums.get(base) {
            return definition
                .variants
                .iter()
                .position(|(name, _)| name == variant)
                .map(|index| index as u32);
        }
        // Built-in `Option`/`Result` follow the v0.3 tag convention. The
        // checker spells match arms with lowercase variants (`some`/`none`,
        // `ok`/`err`); both spellings are accepted here for MIR lowering.
        match (base, variant) {
            ("Option", "Some" | "some") => Some(0),
            ("Option", "None" | "none") => Some(1),
            ("Result", "Ok" | "ok") => Some(0),
            ("Result", "Err" | "err") => Some(1),
            _ => None,
        }
    }
}

/// Context shared by the conservative fresh-return scan (v0.5 M23C 92nd/93rd
/// slices): the declaration tables and the in-progress fresh-return sets used
/// to classify `?` operands.
struct FreshReturnCtx<'a> {
    decls: &'a DeclInfo,
    self_type: Option<&'a str>,
    fresh_fns: &'a HashSet<String>,
    fresh_methods: &'a HashSet<String>,
}

/// Conservative local variable state for fresh-return and known-receiver
/// method proof (v0.5 M23C 98th/99th slices). `tainted` wins over `fresh`;
/// conflicting or unknown receiver types remove the name from `var_types`.
#[derive(Default)]
struct FreshLocals {
    fresh: HashSet<String>,
    tainted: HashSet<String>,
    var_types: HashMap<String, String>,
    bad_var_types: HashSet<String>,
}

/// Record a conservative receiver type for a local name, marking the name
/// unusable when a conflicting type is already known (v0.5 M23C 105th/106th
/// slices). Unknown empty types and already-bad names stay unproven.
fn record_fresh_local_type(locals: &mut FreshLocals, name: &str, ty_name: &str) {
    if ty_name.is_empty() || locals.bad_var_types.contains(name) {
        return;
    }
    match locals.var_types.get(name) {
        Some(old) if old != ty_name => {
            locals.var_types.remove(name);
            locals.bad_var_types.insert(name.to_string());
        }
        Some(_) => {}
        None => {
            locals.var_types.insert(name.to_string(), ty_name.to_string());
        }
    }
}

/// Taint every pattern binding name conservatively (v0.5 M23C 98th slice).
fn taint_pattern_names(pattern: &Pattern, locals: &mut FreshLocals) {
    match &pattern.kind {
        PatternKind::Variant { name, args } => {
            locals.tainted.insert(name.name.clone());
            if let Some(args) = args {
                for arg in args {
                    taint_pattern_names(arg, locals);
                }
            }
        }
        _ => {}
    }
}

/// Collect explicit `return` expressions from a function body plus whether
/// the body contains a blocker (unsafe, or `?` on a non-fresh operand) that
/// prevents proving a fresh return (v0.5 M23C 92nd/93rd slices).
fn collect_fn_returns<'a>(
    block: &'a Block,
    returns: &mut Vec<&'a Expr>,
    bad_return: &mut bool,
    blocker: &mut bool,
    ctx: &FreshReturnCtx<'_>,
) {
    for stmt in &block.stmts {
        match stmt {
            Stmt::Let(item) => {
                if expr_has_blocker(&item.value, ctx) {
                    *blocker = true;
                }
            }
            Stmt::Expr(item) => {
                if expr_has_blocker(&item.expr, ctx) {
                    *blocker = true;
                }
            }
            Stmt::Assign(item) => {
                if expr_has_blocker(&item.target, ctx)
                    || expr_has_blocker(&item.value, ctx)
                {
                    *blocker = true;
                }
            }
            Stmt::If(item) => {
                collect_if_returns(item, returns, bad_return, blocker, ctx)
            }
            Stmt::While(item) => {
                if expr_has_blocker(&item.cond, ctx) {
                    *blocker = true;
                }
                collect_fn_returns(
                    &item.body,
                    returns,
                    bad_return,
                    blocker,
                    ctx,
                );
            }
            Stmt::For(item) => {
                if expr_has_blocker(&item.iter, ctx) {
                    *blocker = true;
                }
                if let Some(end) = &item.range_end {
                    if expr_has_blocker(end, ctx) {
                        *blocker = true;
                    }
                }
                collect_fn_returns(
                    &item.body,
                    returns,
                    bad_return,
                    blocker,
                    ctx,
                );
            }
            Stmt::Match(item) => {
                if expr_has_blocker(&item.scrutinee, ctx) {
                    *blocker = true;
                }
                for arm in &item.arms {
                    collect_fn_returns(
                        &arm.body,
                        returns,
                        bad_return,
                        blocker,
                        ctx,
                    );
                }
            }
            Stmt::Return(item) => match &item.value {
                Some(value) => {
                    if expr_has_blocker(value, ctx) {
                        *blocker = true;
                    }
                    returns.push(value);
                }
                None => *bad_return = true,
            },
            Stmt::Break(_) | Stmt::Continue(_) => {}
            Stmt::Block(block) => {
                collect_fn_returns(block, returns, bad_return, blocker, ctx);
            }
        }
    }
}

fn collect_if_returns<'a>(
    item: &'a IfStmt,
    returns: &mut Vec<&'a Expr>,
    bad_return: &mut bool,
    blocker: &mut bool,
    ctx: &FreshReturnCtx<'_>,
) {
    if expr_has_blocker(&item.cond, ctx) {
        *blocker = true;
    }
    collect_fn_returns(&item.then_block, returns, bad_return, blocker, ctx);
    match &item.else_branch {
        Some(ElseBranch::ElseIf(nested)) => {
            collect_if_returns(nested, returns, bad_return, blocker, ctx);
        }
        Some(ElseBranch::Else(block)) => {
            collect_fn_returns(block, returns, bad_return, blocker, ctx);
        }
        None => {}
    }
}

/// True when an expression contains an unsafe block or a `?` whose operand
/// is not proven fresh (v0.5 M23C 92nd/93rd slices). A `?` on a proven-fresh
/// `Option`/`Result` operand returns that fresh enum block on the error path,
/// so it is a fresh return path like an explicit `return`.
fn expr_has_blocker(expr: &Expr, ctx: &FreshReturnCtx<'_>) -> bool {
    match &expr.kind {
        ExprKind::Try(inner) => {
            expr_has_blocker(inner, ctx)
                || !ctx.decls.fresh_return_expr(
                    inner,
                    ctx.self_type,
                    ctx.fresh_fns,
                    ctx.fresh_methods,
                )
        }
        ExprKind::UnsafeBlock(_) => true,
        ExprKind::Call { callee, args } => {
            expr_has_blocker(callee, ctx)
                || args.iter().any(|arg| expr_has_blocker(arg, ctx))
        }
        ExprKind::MethodCall { receiver, args, .. } => {
            expr_has_blocker(receiver, ctx)
                || args.iter().any(|arg| expr_has_blocker(arg, ctx))
        }
        ExprKind::Field { receiver, .. } => expr_has_blocker(receiver, ctx),
        ExprKind::Index { target, index } => {
            expr_has_blocker(target, ctx) || expr_has_blocker(index, ctx)
        }
        ExprKind::Unary { operand, .. } => expr_has_blocker(operand, ctx),
        ExprKind::Binary { left, right, .. } => {
            expr_has_blocker(left, ctx) || expr_has_blocker(right, ctx)
        }
        ExprKind::Cast { expr, .. } => expr_has_blocker(expr, ctx),
        ExprKind::Array(items) => {
            items.iter().any(|item| expr_has_blocker(item, ctx))
        }
        ExprKind::ArrayRepeat { elem, len } => {
            expr_has_blocker(elem, ctx) || expr_has_blocker(len, ctx)
        }
        ExprKind::StructLiteral { fields, .. } => fields
            .iter()
            .any(|field| expr_has_blocker(&field.value, ctx)),
        ExprKind::Paren(inner) => expr_has_blocker(inner, ctx),
        // Lambda bodies lower to separate functions; their `?`/returns do not
        // affect the enclosing function.
        ExprKind::Lambda { .. }
        | ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Char(_)
        | ExprKind::Bool(_)
        | ExprKind::Unit
        | ExprKind::None
        | ExprKind::SelfExpr
        | ExprKind::Path(_)
        | ExprKind::Error => false,
    }
}

/// Last path segment of a type expression, ignoring type arguments. Used to
/// look up trait declarations from impl headers (v0.5 M23C 35th slice).
fn type_expr_path_name(ty: &TypeExpr) -> Option<String> {
    match &ty.kind {
        TypeExprKind::Path { path, .. } => path.segments.last().map(|ident| ident.name.clone()),
        _ => None,
    }
}

fn type_expr_args(ty: &TypeExpr) -> &[TypeExpr] {
    match &ty.kind {
        TypeExprKind::Path { args, .. } => args,
        _ => &[],
    }
}

/// Wrap a trait method signature and default body into a `FnDecl` so the
/// ordinary impl-method lowering path can emit it (v0.5 M23C 35th slice).
fn default_method_decl(sig: &FnSig, body: &Block) -> FnDecl {
    FnDecl {
        visibility: Visibility::Public,
        name: sig.name.clone(),
        generics: None,
        params: sig.params.clone(),
        ret: sig.ret.clone(),
        where_clause: None,
        body: body.clone(),
        is_extern: false,
        extern_library: None,
        span: sig.span,
    }
}

/// Substitute trait type parameters by the impl-header arguments inside a
/// default method signature (v0.5 M23C 36th slice). The default body is left
/// untouched; its `T`/`Self` annotations are resolved at instantiation.
fn subst_type_expr(ty: &TypeExpr, map: &[(String, TypeExpr)]) -> TypeExpr {
    match &ty.kind {
        TypeExprKind::Path { path, args } => {
            if args.is_empty() && path.segments.len() == 1 {
                let name = &path.segments[0].name;
                if let Some((_, replacement)) = map.iter().find(|(param, _)| param == name) {
                    return replacement.clone();
                }
            }
            TypeExpr {
                kind: TypeExprKind::Path {
                    path: path.clone(),
                    args: args
                        .iter()
                        .map(|arg| subst_type_expr(arg, map))
                        .collect(),
                },
                span: ty.span,
            }
        }
        TypeExprKind::Array { elem, len } => TypeExpr {
            kind: TypeExprKind::Array {
                elem: Box::new(subst_type_expr(elem, map)),
                len: len.clone(),
            },
            span: ty.span,
        },
        TypeExprKind::Ref { mutable, ty: inner } => TypeExpr {
            kind: TypeExprKind::Ref {
                mutable: *mutable,
                ty: Box::new(subst_type_expr(inner, map)),
            },
            span: ty.span,
        },
        TypeExprKind::Fn { params, ret } => TypeExpr {
            kind: TypeExprKind::Fn {
                params: params
                    .iter()
                    .map(|param| subst_type_expr(param, map))
                    .collect(),
                ret: Box::new(subst_type_expr(ret, map)),
            },
            span: ty.span,
        },
        TypeExprKind::Option(inner) => TypeExpr {
            kind: TypeExprKind::Option(Box::new(subst_type_expr(inner, map))),
            span: ty.span,
        },
        TypeExprKind::Unit | TypeExprKind::Error => ty.clone(),
    }
}

fn type_expr_name(ty: &TypeExpr) -> Option<String> {
    match &ty.kind {
        TypeExprKind::Path { path, args } => {
            let name = path.segments.last()?.name.clone();
            if args.is_empty() {
                Some(name)
            } else {
                // Spell type arguments the way MIR prints them so the symbol
                // of `impl Box<Int>` matches call sites that derive the type
                // from MIR (`Box<i64>`) (v0.5 M23C 34th slice).
                Some(format!(
                    "{name}<{}>",
                    args.iter()
                        .filter_map(type_expr_name)
                        .map(|arg| mir_type_spelling(&arg))
                        .collect::<Vec<_>>()
                        .join(",")
                ))
            }
        }
        // Composite type arguments (`T?` Option sugar, `[T]` arrays and
        // `fn(...) -> T` pointers) inside generic instantiations canonicalize
        // through the same receiver spellings (`Box<Inner?>` ->
        // `Box<Option<Inner>>`, `Box<[Inner]>` -> `Box<[Inner]>`, v0.5 M23C
        // 127th slice).
        TypeExprKind::Array { .. }
        | TypeExprKind::Option(_)
        | TypeExprKind::Fn { .. } => {
            let name = receiver_type_name(ty);
            if name.is_empty() {
                None
            } else {
                Some(name)
            }
        }
        _ => None,
    }
}

/// Map a surface type name (or nested spelling) to the MIR text used in
/// canonical struct/enum names. User-named types pass through unchanged.
fn mir_type_spelling(name: &str) -> String {
    match name {
        "Unit" | "Void" => "unit".to_string(),
        "Bool" => "bool".to_string(),
        "Char" => "char".to_string(),
        "String" => "string".to_string(),
        "Int" => "i64".to_string(),
        "Float" | "Float64" => "f64".to_string(),
        "Float32" => "f32".to_string(),
        other if IntTy::from_name(other).is_some() => {
            int_ty(IntTy::from_name(other).unwrap()).to_string()
        }
        other => {
            // Nested spellings (`Box<Int>`) already recurse; rewrite only the
            // base name before any `<`.
            if let Some((base, rest)) = other.split_once('<') {
                format!("{}<{}", mir_type_spelling(base), rest)
            } else {
                other.to_string()
            }
        }
    }
}

fn base_type_name(name: &str) -> &str {
    name.split('<').next().unwrap_or(name).trim()
}

/// Canonical receiver type name from a parameter/annotated local type,
/// stripping reference layers (`&Box` -> `Box`) and spelling array types as
/// `[Elem]` so index-projection receivers can recover the element type
/// (v0.5 M23C 99th/101st slices).
fn receiver_type_name(ty: &TypeExpr) -> String {
    match &ty.kind {
        TypeExprKind::Ref { ty, .. } => receiver_type_name(ty),
        TypeExprKind::Array { elem, .. } => {
            let inner = receiver_type_name(elem);
            if inner.is_empty() {
                String::new()
            } else {
                format!("[{inner}]")
            }
        }
        TypeExprKind::Path { .. } => type_expr_name(ty).unwrap_or_default(),
        // `T?` is surface sugar for `Option<T>`; normalize it so payload
        // receivers resolve their `Option`/`Result` type (v0.5 M23C 107th
        // slice).
        TypeExprKind::Option(inner) => {
            let inner_name = receiver_type_name(inner);
            if inner_name.is_empty() {
                String::new()
            } else {
                format!("Option<{inner_name}>")
            }
        }
        // Function pointer types encode their declared return receiver type
        // as `fn()->{Ret}` so calls through function-pointer parameters,
        // locals and returned function pointers resolve their result receiver
        // type (v0.5 M23C 125th slice).
        TypeExprKind::Fn { ret, .. } => {
            let ret_name = receiver_type_name(ret);
            if ret_name.is_empty() {
                String::new()
            } else {
                format!("fn()->{ret_name}")
            }
        }
        _ => String::new(),
    }
}

/// Payload type name of a zero-argument `unwrap`/`unwrap_err` on a known
/// `Option<T>`/`Result<T, E>` receiver type spelling (`Option<Inner>` +
/// `unwrap` -> `Inner`, `Result<Inner, Box>` + `unwrap_err` -> `Box`).
/// Non-`Option`/`Result` spellings, missing type arguments and mismatched
/// extractors yield an empty name and stay unproven (v0.5 M23C 104th slice).
fn option_result_payload_type_name(name: &str, method: &str) -> String {
    let trimmed = name.trim();
    let Some(open) = trimmed.find('<') else {
        return String::new();
    };
    if !trimmed.ends_with('>') || open + 1 >= trimmed.len() {
        return String::new();
    }
    let base = trimmed[..open].trim();
    let body = &trimmed[open + 1..trimmed.len() - 1];
    let args = split_top_level_generic_args(body);
    match (base, method) {
        ("Option", "unwrap") if args.len() == 1 => args[0].to_string(),
        ("Result", "unwrap") if args.len() == 2 => args[0].to_string(),
        ("Result", "unwrap_err") if args.len() == 2 => args[1].to_string(),
        _ => String::new(),
    }
}

/// Split canonical generic argument text on top-level commas while keeping
/// nested `<...>`/`[...]`/`(...)` groups intact (v0.5 M23C 104th slice).
fn split_top_level_generic_args(body: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (index, ch) in body.char_indices() {
        match ch {
            '<' | '[' | '(' => depth += 1,
            '>' | ']' | ')' => depth -= 1,
            ',' if depth == 0 => {
                out.push(body[start..index].trim());
                start = index + 1;
            }
            _ => {}
        }
    }
    let tail = body[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

/// Element type name of an array receiver type spelling (`[Inner]` ->
/// `Inner`, `[[Inner]]` -> `[Inner]`); non-array spellings yield an empty
/// name and stay unproven (v0.5 M23C 101st slice).
fn array_element_type_name(name: &str) -> String {
    let trimmed = name.trim();
    let Some(rest) = trimmed.strip_prefix('[') else {
        return String::new();
    };
    let Some(inner) = rest.strip_suffix(']') else {
        return String::new();
    };
    inner.trim().to_string()
}

/// Receiver type of built-in array methods: `get` (1 arg) and `pop` (0 args)
/// yield `Option<Elem>`, `slice` (2 args) yields the array itself (v0.5 M23C
/// 115th slice).
fn array_method_receiver_result_type(
    base: &str,
    method: &str,
    args_len: usize,
) -> String {
    let elem = array_element_type_name(base);
    if elem.is_empty() {
        return String::new();
    }
    match (method, args_len) {
        ("get", 1) | ("pop", 0) => format!("Option<{elem}>"),
        ("slice", 2) => base.trim().to_string(),
        ("len", 0) => "Int".to_string(),
        ("is_empty", 0) | ("contains", 1) => "Bool".to_string(),
        _ => String::new(),
    }
}

/// Receiver type of built-in `String` methods: scalar/boolean predicates,
/// `String` transforms, `Option<Int>` (`parse_int`) and `[String]` splits
/// (v0.5 M23C 128th slice). Non-string receivers and mismatched argument
/// counts stay empty.
fn string_method_receiver_result_type(
    base: &str,
    method: &str,
    args_len: usize,
) -> String {
    let trimmed = base.trim();
    let base_name = base_type_name(trimmed);
    if base_name != "String" && base_name != "string" {
        return String::new();
    }
    match (method, args_len) {
        ("len", 0) => "Int".to_string(),
        ("is_empty", 0) => "Bool".to_string(),
        ("contains", 1) | ("starts_with", 1) | ("ends_with", 1) => {
            "Bool".to_string()
        }
        ("split", 1) | ("chars", 0) => "[String]".to_string(),
        ("trim", 0) | ("to_upper", 0) | ("to_lower", 0) | ("to_string", 0) => {
            "String".to_string()
        }
        ("parse_int", 0) => "Option<Int>".to_string(),
        _ => String::new(),
    }
}

/// Receiver type of `std::string::{byte_slice,byte_find,byte_at}`
/// module-qualified calls: `byte_slice` yields `String`, `byte_find`/`byte_at`
/// yield `Int`. Non-string/unknown first-argument receivers and mismatched
/// argument counts stay empty (v0.5 M23C 132nd slice).
fn string_call_receiver_result_type(
    function: &str,
    args_len: usize,
    receiver_ty: &str,
) -> String {
    let trimmed = receiver_ty.trim();
    let base_name = base_type_name(trimmed);
    if base_name != "String" && base_name != "string" {
        return String::new();
    }
    match (function, args_len) {
        ("byte_slice", 3) => "String".to_string(),
        ("byte_find", 2) | ("byte_at", 2) => "Int".to_string(),
        _ => String::new(),
    }
}

/// Receiver type of `std::map::{get,keys,len}` module-qualified calls whose
/// first argument is a `Map<K, V>` receiver: `get` yields `Option<V>`,
/// `keys` yields `[K]` and `len` yields `Int`. Non-map/unknown receivers,
/// missing type arguments and mismatched argument counts stay empty
/// (v0.5 M23C 136th slice).
fn map_call_receiver_result_type(
    function: &str,
    args_len: usize,
    receiver_ty: &str,
) -> String {
    let trimmed = receiver_ty.trim();
    if base_type_name(trimmed) != "Map" {
        return String::new();
    }
    let type_args = type_name_generic_args(trimmed);
    if type_args.len() != 2 {
        return String::new();
    }
    match (function, args_len) {
        ("get", 2) => format!("Option<{}>", type_args[1].trim()),
        ("keys", 1) => format!("[{}]", type_args[0].trim()),
        ("len", 1) => "Int".to_string(),
        _ => String::new(),
    }
}

/// Receiver type of `std::path::{join,basename,dirname,extension}`
/// module-qualified calls whose first argument is a string receiver:
/// `join`/`basename`/`dirname` yield `String`, `extension` yields
/// `Option<String>`. Non-string/unknown receivers and mismatched argument
/// counts stay empty (v0.5 M23C 137th slice).
fn path_call_receiver_result_type(
    function: &str,
    args_len: usize,
    receiver_ty: &str,
) -> String {
    let base_name = base_type_name(receiver_ty.trim());
    if base_name != "String" && base_name != "string" {
        return String::new();
    }
    match (function, args_len) {
        ("join", 2) | ("basename", 1) | ("dirname", 1) => "String".to_string(),
        ("extension", 1) => "Option<String>".to_string(),
        _ => String::new(),
    }
}

/// Receiver type of `std::cli::{args,env}` module-qualified calls: `args`
/// yields `[String]`; `env` yields `Option<String>` when its argument is a
/// string receiver. Mismatched argument counts and non-string `env` receivers
/// stay empty (v0.5 M23C 137th slice).
fn cli_call_receiver_result_type(
    function: &str,
    args_len: usize,
    receiver_ty: &str,
) -> String {
    match (function, args_len) {
        ("args", 0) => "[String]".to_string(),
        ("env", 1) => {
            let base_name = base_type_name(receiver_ty.trim());
            if base_name == "String" || base_name == "string" {
                "Option<String>".to_string()
            } else {
                String::new()
            }
        }
        _ => String::new(),
    }
}

/// Receiver type of `std::fs` module-qualified calls whose first argument is
/// a string receiver: `exists`/`is_dir` yield `Bool`, `read_text` yields
/// `Result<String,Error>`, `list_dir` yields `Result<[String],Error>` and
/// `write_text`/`write_bytes`/`copy`/`remove` yield `Result<Unit,Error>`.
/// Non-string/unknown receivers and mismatched argument counts stay empty
/// (v0.5 M23C 138th slice).
fn fs_call_receiver_result_type(
    function: &str,
    args_len: usize,
    receiver_ty: &str,
) -> String {
    let base_name = base_type_name(receiver_ty.trim());
    if base_name != "String" && base_name != "string" {
        return String::new();
    }
    match (function, args_len) {
        ("exists", 1) | ("is_dir", 1) => "Bool".to_string(),
        ("read_text", 1) => "Result<String,Error>".to_string(),
        ("list_dir", 1) => "Result<[String],Error>".to_string(),
        ("write_text", 2) | ("write_bytes", 2) | ("copy", 2)
        | ("mkdir", 1) | ("remove", 1) => "Result<Unit,Error>".to_string(),
        _ => String::new(),
    }
}

/// Receiver type of `std::io` module-qualified calls: `read_line` yields
/// `Result<String,Error>`, `stdin`/`stdout`/`stderr` yield `Result<Int,Error>`
/// and `write`/`flush` yield `Result<Unit,Error>`. Mismatched argument counts
/// stay empty (v0.5 M23C 138th slice).
fn io_call_receiver_result_type(function: &str, args_len: usize) -> String {
    match (function, args_len) {
        ("read_line", 0) => "Result<String,Error>".to_string(),
        ("stdin", 0) | ("stdout", 0) | ("stderr", 0) => {
            "Result<Int,Error>".to_string()
        }
        ("write", 2) | ("flush", 1) => "Result<Unit,Error>".to_string(),
        _ => String::new(),
    }
}

/// Receiver type of `std::process` module-qualified calls whose first
/// argument receiver type matches the declared parameter: string-receiver
/// `run` yields `Result<Output,Error>`, `spawn`/`stdout_write` yield `Int`;
/// `Int`-handle `poll`/`write` yield `Int`, `read` yields `String`, `wait`
/// yields `Int`, `close_stdin` yields `Unit` and `stdin_read` yields `String`.
/// Non-matching receivers and mismatched argument counts stay empty (v0.5
/// M23C 139th slice).
fn process_call_receiver_result_type(
    function: &str,
    args_len: usize,
    receiver_ty: &str,
) -> String {
    let base_name = base_type_name(receiver_ty.trim());
    let is_string = base_name == "String" || base_name == "string";
    let is_int = base_name == "Int";
    match (function, args_len) {
        ("run", 2) if is_string => "Result<Output,Error>".to_string(),
        ("spawn", 2) | ("stdout_write", 1) if is_string => "Int".to_string(),
        ("poll", 2) | ("write", 2) if is_int => "Int".to_string(),
        ("read", 2) | ("stdin_read", 1) if is_int => "String".to_string(),
        ("wait", 1) if is_int => "Int".to_string(),
        ("close_stdin", 1) if is_int => "Unit".to_string(),
        _ => String::new(),
    }
}

/// Receiver type of `std::json` module-qualified calls: `parse` yields
/// `Result<Json,Error>` for a string receiver and `stringify` yields `String`
/// for a `Json` receiver. Non-matching receivers and mismatched argument
/// counts stay empty (v0.5 M23C 140th slice).
fn json_call_receiver_result_type(
    function: &str,
    args_len: usize,
    receiver_ty: &str,
) -> String {
    let base_name = base_type_name(receiver_ty.trim());
    match (function, args_len) {
        ("parse", 1) if base_name == "String" || base_name == "string" => {
            "Result<Json,Error>".to_string()
        }
        ("stringify", 1) if base_name == "Json" => "String".to_string(),
        _ => String::new(),
    }
}

/// Receiver type of `std::dynlib` module-qualified calls: string-receiver
/// `open` yields `Result<Module,Error>`; `Module`-receiver `close` yields
/// `Unit`, `abi_version`/`info`/`has_symbol` yield `Result<Int,Error>`/
/// `Result<String,Error>`/`Result<Bool,Error>` and `last_error` yields
/// `String`. Non-matching receivers and mismatched argument counts stay empty
/// (v0.5 M23C 141st slice).
fn dynlib_call_receiver_result_type(
    function: &str,
    args_len: usize,
    receiver_ty: &str,
) -> String {
    let base_name = base_type_name(receiver_ty.trim());
    let is_string = base_name == "String" || base_name == "string";
    let is_module = base_name == "Module";
    match (function, args_len) {
        ("open", 1) if is_string => "Result<Module,Error>".to_string(),
        ("close", 1) if is_module => "Unit".to_string(),
        ("abi_version", 1) if is_module => "Result<Int,Error>".to_string(),
        ("info", 1) if is_module => "Result<String,Error>".to_string(),
        ("has_symbol", 2) if is_module => "Result<Bool,Error>".to_string(),
        ("last_error", 1) if is_module => "String".to_string(),
        _ => String::new(),
    }
}

/// Receiver type of built-in primitive scalar methods supported by the MIR
/// backend: zero-argument `to_string()` on integer/float/`Bool`/`Char`
/// receivers yields `String`. Other methods (`abs`/`sqrt` are not lowered by
/// the MIR backend), mismatched arity and non-primitive receivers stay empty
/// (v0.5 M23C 130th slice).
fn primitive_method_receiver_result_type(
    base: &str,
    method: &str,
    args_len: usize,
) -> String {
    if method != "to_string" || args_len != 0 {
        return String::new();
    }
    let base_name = base_type_name(base.trim());
    match base_name {
        "Int" | "Int8" | "Int16" | "Int32" | "Int64" | "UInt8" | "UInt16"
        | "UInt32" | "UInt64" | "i8" | "i16" | "i32" | "i64" | "u8" | "u16"
        | "u32" | "u64" | "Float" | "Float32" | "Float64" | "f32" | "f64"
        | "Bool" | "bool" | "Char" | "char" => "String".to_string(),
        _ => String::new(),
    }
}

/// Receiver type of built-in `Map<K, V>` methods: `get(k)` yields
/// `Option<V>`, `keys()` yields `[K]` and `len()` yields `Int`. Non-map
/// receivers, missing type arguments and mismatched argument counts stay
/// empty (v0.5 M23C 131st slice).
fn map_method_receiver_result_type(
    base: &str,
    method: &str,
    args_len: usize,
) -> String {
    let trimmed = base.trim();
    if base_type_name(trimmed) != "Map" {
        return String::new();
    }
    let type_args = type_name_generic_args(trimmed);
    if type_args.len() != 2 {
        return String::new();
    }
    match (method, args_len) {
        ("get", 1) => format!("Option<{}>", type_args[1].trim()),
        ("keys", 0) => format!("[{}]", type_args[0].trim()),
        ("len", 0) => "Int".to_string(),
        _ => String::new(),
    }
}

/// Receiver type of `std::vec::{get,pop,slice,len,contains}` module-qualified
/// calls, mirroring the array method forms (v0.5 M23C 115th/129th slices).
fn vec_call_receiver_result_type(
    function: &str,
    args_len: usize,
    receiver_ty: &str,
) -> String {
    let elem = array_element_type_name(receiver_ty);
    if elem.is_empty() {
        return String::new();
    }
    match (function, args_len) {
        ("get", 2) | ("pop", 1) => format!("Option<{elem}>"),
        ("slice", 3) => receiver_ty.trim().to_string(),
        ("len", 1) => "Int".to_string(),
        ("contains", 2) => "Bool".to_string(),
        _ => String::new(),
    }
}

/// Top-level generic arguments of a canonical receiver type spelling
/// (`Box<Inner>` -> `["Inner"]`, `Map<Int,Inner>` -> `["Int","Inner"]`);
/// non-instantiated spellings yield an empty list (v0.5 M23C 113th slice).
fn type_name_generic_args(name: &str) -> Vec<String> {
    let trimmed = name.trim();
    let Some(open) = trimmed.find('<') else {
        return Vec::new();
    };
    if !trimmed.ends_with('>') || open + 1 >= trimmed.len() {
        return Vec::new();
    }
    let body = &trimmed[open + 1..trimmed.len() - 1];
    split_top_level_generic_args(body)
        .into_iter()
        .map(|arg| arg.to_string())
        .collect()
}

/// Replace whole identifier tokens matching declared generic parameter names
/// with the corresponding instantiated type arguments while leaving other
/// text intact (`T` -> `Inner`, `[T]` -> `[Inner]`, `Box<T>` ->
/// `Box<Inner>`) (v0.5 M23C 113th slice).
fn substitute_type_name_params(
    text: &str,
    params: &[String],
    args: &[String],
) -> String {
    if params.is_empty() || args.is_empty() {
        return text.to_string();
    }
    let mut out = String::new();
    let mut token = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            token.push(ch);
            continue;
        }
        if !token.is_empty() {
            push_substituted_token(&mut out, &token, params, args);
            token.clear();
        }
        out.push(ch);
    }
    if !token.is_empty() {
        push_substituted_token(&mut out, &token, params, args);
    }
    out
}

fn push_substituted_token(
    out: &mut String,
    token: &str,
    params: &[String],
    args: &[String],
) {
    if let Some(index) = params.iter().position(|param| param == token) {
        if let Some(arg) = args.get(index) {
            out.push_str(arg);
            return;
        }
    }
    out.push_str(token);
}

/// Whether a declared type spelling mentions any generic parameter name as a
/// whole identifier token (`Box<T>` mentions `T`, `[A]` mentions `A`)
/// (v0.5 M23C 121st slice).
fn type_name_mentions_generic(text: &str, params: &[String]) -> bool {
    let mut token = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            token.push(ch);
            continue;
        }
        if !token.is_empty() {
            if params.iter().any(|param| param == &token) {
                return true;
            }
            token.clear();
        }
    }
    if !token.is_empty() && params.iter().any(|param| param == &token) {
        return true;
    }
    false
}

/// Bind generic parameters by matching a declared type pattern against an
/// actual receiver type spelling (`Box<T>` against `Box<Inner>` binds
/// `T = Inner`, `[T]` against `[Inner]` binds `T = Inner`). Direct generic
/// parameter patterns bind the whole spelling; concrete patterns without
/// generic parameters are ignored; missing or mismatched actual spellings
/// fail closed (v0.5 M23C 121st slice).
fn bind_pattern_generic_args(
    pattern: &str,
    actual: &str,
    params: &[String],
    bound: &mut [Option<String>],
) -> bool {
    let pattern = pattern.trim();
    let actual = actual.trim();
    if pattern.is_empty() {
        return true;
    }
    if let Some(index) = params.iter().position(|param| param == pattern) {
        if actual.is_empty() {
            return false;
        }
        match &bound[index] {
            Some(previous) if previous != actual => return false,
            Some(_) => return true,
            None => {
                bound[index] = Some(actual.to_string());
                return true;
            }
        }
    }
    if !type_name_mentions_generic(pattern, params) {
        return true;
    }
    if actual.is_empty() {
        return false;
    }
    let pattern_elem = array_element_type_name(pattern);
    if !pattern_elem.is_empty() {
        let actual_elem = array_element_type_name(actual);
        if actual_elem.is_empty() {
            return false;
        }
        return bind_pattern_generic_args(
            &pattern_elem,
            &actual_elem,
            params,
            bound,
        );
    }
    let pattern_args = type_name_generic_args(pattern);
    if !pattern_args.is_empty() {
        if base_type_name(pattern) != base_type_name(actual) {
            return false;
        }
        let actual_args = type_name_generic_args(actual);
        if actual_args.len() != pattern_args.len() {
            return false;
        }
        for (pattern_arg, actual_arg) in
            pattern_args.iter().zip(&actual_args)
        {
            if !bind_pattern_generic_args(
                pattern_arg,
                actual_arg,
                params,
                bound,
            ) {
                return false;
            }
        }
        return true;
    }
    true
}

/// `"Option"`/`"Result"` base name for an enum value or reference to one
/// (`ptr<enum<Option<T>>>`, `ptr<ptr<enum<Result<T, E>>>>`) (v0.5 M23C 58th
/// slice). Returns `None` for other types and user enums.
fn option_result_enum_base(ty: &MirTy) -> Option<&'static str> {
    let mut cur = ty;
    for _ in 0..3 {
        let MirTy::Ptr(inner) = cur else {
            return None;
        };
        cur = inner.as_ref();
        if let MirTy::Enum(name) = cur {
            let base = base_type_name(name);
            if base == "Option" {
                return Some("Option");
            }
            if base == "Result" {
                return Some("Result");
            }
            return None;
        }
    }
    None
}

/// True when `ty` is an `Option<String>` or `Result<String, _>` carrier
/// (v0.6.18): the success payload (tag 0) is a `String` whose ownership is
/// managed by the ok/some construction and match/?/unwrap extraction paths.
fn is_option_result_string_ty(ty: &MirTy) -> bool {
    let MirTy::Ptr(inner) = ty else {
        return false;
    };
    let MirTy::Enum(name) = inner.as_ref() else {
        return false;
    };
    let base = base_type_name(name);
    if base != "Option" && base != "Result" {
        return false;
    }
    type_name_generic_args(name)
        .into_iter()
        .next()
        .map(|arg| arg.trim() == "string" || arg.trim() == "String")
        .unwrap_or(false)
}

/// Root local name of a place expression (`s`, `s.inner`, `xs[i]`), used to
/// mark escaped mutable struct bindings (v0.5 M23C thirty-eighth slice).
fn root_path_name(expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Path(path) if path.segments.len() == 1 => {
            Some(path.segments[0].name.clone())
        }
        ExprKind::Field { receiver, .. } => root_path_name(receiver),
        ExprKind::Index { target, .. } => root_path_name(target),
        ExprKind::Paren(inner) => root_path_name(inner),
        _ => None,
    }
}

/// Name of a direct local binding (`x`, `(x)`); field and index projections
/// name only an element, never the whole aggregate array binding.
/// Collect variable names used in alias-capable positions anywhere in the
/// function body (v0.6.16). Reassignment release is suppressed for those
/// names because a later alias can survive across a loop back-edge after the
/// source-ordered escape marking has already emitted the release.
fn collect_string_escape_names(block: &Block) -> HashSet<String> {
    let mut names = HashSet::new();
    scan_escape_block(block, &mut names);
    names
}

fn scan_escape_block(block: &Block, names: &mut HashSet<String>) {
    for stmt in &block.stmts {
        scan_escape_stmt(stmt, names);
    }
}

fn scan_escape_stmt(stmt: &Stmt, names: &mut HashSet<String>) {
    match stmt {
        Stmt::Let(item) => {
            if !syntactic_fresh_string(&item.value) {
                scan_escape_expr(&item.value, true, names);
            }
        }
        Stmt::Expr(item) => scan_escape_expr(&item.expr, false, names),
        Stmt::Assign(item) => {
            if !syntactic_fresh_string(&item.value) {
                scan_escape_expr(&item.value, true, names);
            }
            if !matches!(item.target.kind, ExprKind::Path(_)) {
                scan_escape_expr(&item.target, true, names);
            }
        }
        Stmt::If(item) => {
            scan_escape_expr(&item.cond, false, names);
            scan_escape_block(&item.then_block, names);
            match &item.else_branch {
                Some(ElseBranch::ElseIf(nested)) => scan_escape_if(nested, names),
                Some(ElseBranch::Else(block)) => scan_escape_block(block, names),
                None => {}
            }
        }
        Stmt::While(item) => {
            scan_escape_expr(&item.cond, false, names);
            scan_escape_block(&item.body, names);
        }
        Stmt::For(item) => {
            scan_escape_expr(&item.iter, false, names);
            if let Some(end) = &item.range_end {
                scan_escape_expr(end, false, names);
            }
            scan_escape_block(&item.body, names);
        }
        Stmt::Match(item) => {
            scan_escape_expr(&item.scrutinee, false, names);
            for arm in &item.arms {
                scan_escape_block(&arm.body, names);
            }
        }
        // A `return` exits the function, so an alias handed to the caller
        // (direct path, `ok(buf)` payload, call argument) cannot outlive a
        // loop back-edge: the return lowering records the involved owned
        // `String` slots in `return_skip_slots` for that exit only and leaves
        // reassignment releases in the rest of the body intact (v0.6.18).
        Stmt::Return(_) => {}
        Stmt::Block(block) => scan_escape_block(block, names),
        Stmt::Break(_) | Stmt::Continue(_) => {}
    }
}

fn scan_escape_if(item: &IfStmt, names: &mut HashSet<String>) {
    scan_escape_expr(&item.cond, false, names);
    scan_escape_block(&item.then_block, names);
    match &item.else_branch {
        Some(ElseBranch::ElseIf(nested)) => scan_escape_if(nested, names),
        Some(ElseBranch::Else(block)) => scan_escape_block(block, names),
        None => {}
    }
}

/// Syntactic approximation of `fresh_string_expr` for the function-level
/// alias scan. Only constructs that always allocate a new `String` (or an
/// immortal literal) qualify; everything else is treated as potentially
/// aliasing its operands.
fn syntactic_fresh_string(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Str(_) => true,
        ExprKind::Paren(inner) => syntactic_fresh_string(inner),
        ExprKind::Binary {
            op: BinaryOp::Add, ..
        } => true,
        ExprKind::MethodCall {
            receiver,
            method,
            args,
        } => match method.name.as_str() {
            "trim" | "to_upper" | "to_lower" if args.is_empty() => {
                !matches!(receiver.kind, ExprKind::Str(_))
            }
            _ => false,
        },
        ExprKind::Call { callee, args } => {
            if let ExprKind::Path(path) = &callee.kind {
                if path.segments.len() == 1
                    && path.segments[0].name == "format"
                    && !args.is_empty()
                {
                    if let ExprKind::Str(template) = &args[0].kind {
                        let parts = parse_format_template(template);
                        if parts.len() >= 2 {
                            return true;
                        }
                    }
                    if let Some(arg) = args.get(1) {
                        return syntactic_fresh_string(arg);
                    }
                }
                if path.segments.len() == 2 {
                    if let Some(module) =
                        builtin_std_module(&path.segments[0].name)
                    {
                        let function = path.segments[1].name.as_str();
                        if (module == "string" && function == "byte_slice")
                            || (module == "json" && function == "stringify")
                        {
                            return true;
                        }
                    }
                }
            }
            false
        }
        _ => false,
    }
}

fn scan_escape_expr(expr: &Expr, escaping: bool, names: &mut HashSet<String>) {
    match &expr.kind {
        ExprKind::Path(path) => {
            if escaping && path.segments.len() == 1 {
                names.insert(path.segments[0].name.clone());
            }
        }
        ExprKind::Paren(inner) => scan_escape_expr(inner, escaping, names),
        ExprKind::Binary { left, right, .. } => {
            scan_escape_expr(left, false, names);
            scan_escape_expr(right, false, names);
        }
        ExprKind::Unary { operand, .. } => {
            scan_escape_expr(operand, false, names);
        }
        ExprKind::Cast { expr: inner, .. } => {
            scan_escape_expr(inner, false, names);
        }
        ExprKind::Try(inner) => scan_escape_expr(inner, true, names),
        ExprKind::Call { callee, args } => {
            let mut module_call = false;
            let mut safe_args = false;
            if let ExprKind::Path(path) = &callee.kind {
                if path.segments.len() == 1 {
                    let name = path.segments[0].name.as_str();
                    match name {
                        "format" => {
                            if let Some(ExprKind::Str(template)) =
                                args.first().map(|arg| &arg.kind)
                            {
                                let parts =
                                    parse_format_template(template);
                                if parts.len() < 2 {
                                    if let Some(arg) = args.get(1) {
                                        scan_escape_expr(arg, true, names);
                                    }
                                }
                            }
                            return;
                        }
                        "print" | "eprint" | "eprintln" | "assert" => {
                            safe_args = true;
                        }
                        _ => {}
                    }
                } else if path.segments.len() == 2 {
                    if let Some(module) =
                        builtin_std_module(&path.segments[0].name)
                    {
                        module_call = true;
                        safe_args = !matches!(module, "vec" | "map");
                    }
                }
            }
            if !module_call
                && !matches!(
                    callee.kind,
                    ExprKind::Path(_)
                )
            {
                scan_escape_expr(callee, false, names);
            }
            for arg in args {
                scan_escape_expr(arg, !safe_args, names);
            }
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
        } => {
            match method.name.as_str() {
                "trim" | "to_upper" | "to_lower" | "len" | "contains"
                | "starts_with" | "ends_with" | "split" | "chars"
                | "parse_int" | "is_empty" | "is_some" | "is_none"
                | "is_ok" | "is_err" => {
                    scan_escape_expr(receiver, false, names);
                    for arg in args {
                        scan_escape_expr(arg, false, names);
                    }
                }
                "to_string" if args.is_empty() => {
                    scan_escape_expr(receiver, true, names);
                }
                _ => {
                    scan_escape_expr(receiver, false, names);
                    for arg in args {
                        scan_escape_expr(arg, true, names);
                    }
                }
            }
        }
        ExprKind::Field { receiver, .. } => {
            scan_escape_expr(receiver, false, names);
        }
        ExprKind::Index { target, index } => {
            scan_escape_expr(target, false, names);
            scan_escape_expr(index, false, names);
        }
        ExprKind::Array(elements) => {
            for element in elements {
                scan_escape_expr(element, true, names);
            }
        }
        ExprKind::ArrayRepeat { elem, len } => {
            scan_escape_expr(elem, true, names);
            scan_escape_expr(len, false, names);
        }
        ExprKind::StructLiteral { fields, .. } => {
            for field in fields {
                scan_escape_expr(&field.value, true, names);
            }
        }
        _ => {}
    }
}

fn direct_path_name(expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Path(path) if path.segments.len() == 1 => {
            Some(path.segments[0].name.clone())
        }
        ExprKind::Paren(inner) => direct_path_name(inner),
        _ => None,
    }
}

/// True when `expr` is a field/index place projection reading an array value
/// borrowed from its container (v0.5 M23C 65th slice).
fn array_projection_expr(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Field { .. } | ExprKind::Index { .. } => true,
        ExprKind::Paren(inner) => array_projection_expr(inner),
        _ => false,
    }
}

/// Root local name plus the field chain of a place expression (`r.mid.leaf`
/// -> `("r", ["mid", "leaf"])`), used by nested-path field replacement
/// (v0.5 M23C 54th slice).
fn field_path_name(expr: &Expr) -> Option<(String, Vec<String>)> {
    match &expr.kind {
        ExprKind::Path(path) if path.segments.len() == 1 => {
            Some((path.segments[0].name.clone(), Vec::new()))
        }
        ExprKind::Field { receiver, field } => {
            let (root, mut fields) = field_path_name(receiver)?;
            fields.push(field.name.clone());
            Some((root, fields))
        }
        ExprKind::Paren(inner) => field_path_name(inner),
        _ => None,
    }
}

/// Start span of a statement, used for MIR `source_loc` markers (M22E).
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
        Stmt::Break(span) | Stmt::Continue(span) => *span,
        Stmt::Block(block) => block.span,
    }
}

// ---------------------------------------------------------------------------
// Per-function lowering
// ---------------------------------------------------------------------------

struct VarInfo {
    slot: SlotId,
    ty: MirTy,
    /// True when the binding owns one `Map` reference that must be released
    /// when its scope ends (v0.5 M23C thirty-seventh slice). Function
    /// parameters and pattern bindings are borrowed and keep this false.
    owned_map: bool,
    /// How this binding owns `Map` references carried by a composite value
    /// (v0.5 M23C thirty-eighth slice).
    agg: AggKind,
    /// A mutable struct value escaped into a container or a user call; its
    /// snapshot is intentionally not released (leak-safe boundary).
    escaped: bool,
    /// True when the binding owns the heap object block produced by a
    /// constructor expression and may free it at scope exit (v0.5 M23C 41st
    /// slice). Borrowed copies, parameters and payload bindings keep this
    /// false.
    owned_obj: bool,
    /// True when the binding owns its own 16-byte array shell and may release
    /// its buffer reference and free the shell at scope exit (v0.5 M23C 43rd
    /// slice). By-value array parameters also own the shell cloned by
    /// `install_params` and release it at function exit (44th slice);
    /// `&[T]`, `for` bindings and match payloads keep this false.
    owned_shell: bool,
    /// True when the binding owns one or more nested object blocks created by
    /// fresh constructor initializers (v0.5 M23C 49th/50th slices). Any
    /// read/assignment of a nested object marks the binding leak-safe.
    nested_owned: bool,
    /// True when the binding owns a freshly allocated (or immortal literal)
    /// `String` reference and may release it at scope exit or reassignment
    /// (v0.6.16). Borrowed aliases, parameters and payload bindings keep this
    /// false.
    owned_str: bool,
}

/// One owned `String` local tracked by a scope frame (v0.6.16).
#[derive(Clone)]
struct StrBinding {
    slot: SlotId,
    escaped: bool,
}

/// Aggregate-carried `Map` ownership for one binding (M23C 38th/39th slices).
#[derive(Clone, Default)]
enum AggKind {
    /// The binding does not own aggregate-carried maps.
    #[default]
    None,
    /// A struct with `Map` leaves reachable through its fields; each leaf's
    /// value is snapshotted in a hidden slot at binding time and released from
    /// that snapshot.
    Struct(Vec<AggSnapshot>),
    /// An enum/`Option`/`Result` with `Map` payloads (including nested enum
    /// payloads); released by tag.
    Enum,
    /// An array whose element type is directly `Map`; released through the
    /// shared buffer reference count.
    Array,
}

/// The runtime leaf kind carried by a struct or enum aggregate.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LeafKind {
    /// One `Map<K, V>` pointer.
    Map,
    /// A directly `[Map]` 16-byte array shell.
    Array,
    /// An enum/`Option`/`Result` carrying a map payload.
    Enum,
}

/// One hidden snapshot of a `Map` leaf owned by a struct binding (M23C 39th
/// slice). `names` records the field path from the binding root so a direct
/// `s.m = x` update can find it again.
#[derive(Clone)]
struct AggSnapshot {
    names: Vec<String>,
    slot: SlotId,
    kind: LeafKind,
    ty: MirTy,
    /// True when a field-projection escape aliased this leaf's `Map` handle
    /// (v0.5 M23C 63rd slice); release skips the snapshot so sibling slots
    /// and the root object still release.
    escaped: bool,
}

/// One `Map` leaf reachable through a struct's fields, with the field-access
/// chain needed to extract it (M23C 39th slice).
#[derive(Clone)]
struct MapLeaf {
    names: Vec<String>,
    /// `(offset, field type)` for each step, outermost first; the last type is
    /// the leaf type.
    steps: Vec<(i64, MirTy)>,
    kind: LeafKind,
    ty: MirTy,
}

/// One payload of an enum variant that carries a map: either directly or via a
/// nested enum/`Option`/`Result` (M23C 39th slice).
#[derive(Clone)]
enum EnumPayloadSpec {
    Map(MirTy),
    Enum(MirTy),
}

/// One aggregate binding recorded in a scope frame for release at exit.
#[derive(Clone)]
struct AggBinding {
    slot: SlotId,
    ty: MirTy,
    snapshots: Vec<AggSnapshot>,
    escaped: bool,
    /// Free the binding's own struct/enum object block after releasing its
    /// carried maps (v0.5 M23C 41st slice). Nested objects are not freed.
    object: bool,
    /// Release and free the binding's own 16-byte array shell after the
    /// carried-map releases above (v0.5 M23C 43rd slice). When `agg` was
    /// `Array`, the aggregate branch already dropped the buffer reference, so
    /// only the shell itself is freed here.
    shell: bool,
    /// The binding was recorded with `AggKind::Array` and released its buffer
    /// (and aggregate elements) through the aggregate branch.
    walk: bool,
    /// Nested object slots created by fresh constructor initializers at any
    /// depth (v0.5 M23C 49th/50th/51st slices). Each slot records its parent
    /// slot (`-1` for the binding root), the field offset (struct parent) or
    /// variant tag (enum parent), the payload index (enum parent) and the
    /// slot's object type.
    nested_slots: Vec<OwnedNestedSlot>,
    /// A nested object slot was read into an alias or mutated; its direct
    /// array shells and object blocks stay leaked (v0.5 M23C 49th/50th slices).
    nested_escaped: bool,
}

/// One nested object slot owned by a binding initialized from a fresh
/// constructor (v0.5 M23C 49th/50th/51st slices). Parents are always pushed
/// before their children, so a slot index is also a valid release-order key.
#[derive(Clone)]
struct OwnedNestedSlot {
    /// Parent slot index, or `-1` when this slot belongs to the root binding.
    parent: i32,
    /// Field offset for a struct parent, variant tag for an enum parent.
    offset: i64,
    /// Payload index for an enum parent (`0` for a struct field).
    index: u32,
    /// The nested object's type.
    ty: MirTy,
}

/// Nested object blocks owned by a binding initialized from a fresh
/// constructor (v0.5 M23C 49th/50th/51st slices).
#[derive(Clone, Default)]
struct OwnedNested {
    slots: Vec<OwnedNestedSlot>,
}

struct LoopContext {
    break_block: BlockId,
    continue_block: BlockId,
    /// Number of active scope frames when the loop was entered; `break` and
    /// `continue` release map locals in the frames above it.
    scope_depth: usize,
}

/// One lexical scope frame (v0.5 M22W). `start` is the `(block, instruction)`
/// position where the scope began; `locals` indexes `MirLocal`s allocated
/// inside it so the end position can be filled in when the scope pops.
struct ScopeFrame {
    start: (BlockId, u32),
    locals: Vec<usize>,
    /// Owned `Map` locals declared in this scope, in declaration order; the
    /// scope exit releases them in reverse (v0.5 M23C thirty-seventh slice).
    maps: Vec<(SlotId, MirTy)>,
    /// Owned aggregate locals whose composite carries direct Maps (v0.5 M23C
    /// thirty-eighth slice), released in reverse after the direct maps.
    aggs: Vec<AggBinding>,
    /// Owned `String` locals declared in this scope, released in reverse
    /// before the aggregate and map locals (v0.6.16).
    strings: Vec<StrBinding>,
}

/// Program-wide monomorphisation state (M23C 27th slice). The symbol set is
/// shared by every nested lowerer so a specialization is emitted at most once,
/// and the first call site (in source order) decides where it is appended.
#[derive(Default)]
struct MonoState {
    /// Specialisation key (function name plus concrete type arguments) and its
    /// MIR symbol.
    symbols: RefCell<HashMap<String, String>>,
}

struct Lowerer<'a> {
    table: &'a TypeTable,
    decls: &'a DeclInfo,
    self_type: Option<String>,
    current: usize,
    next_reg: VReg,
    next_slot: SlotId,
    scopes: Vec<HashMap<String, VarInfo>>,
    scope_frames: Vec<ScopeFrame>,
    loops: Vec<LoopContext>,
    /// Scope depths of the enclosing `if`/`while`/`for`/`match` bodies.
    /// Assignments to bindings declared outside these bodies are
    /// path-dependent and stay leak-safe (v0.5 M23C 42nd slice).
    control_depths: Vec<usize>,
    function: MirFunction,
    /// Nesting depth of `unsafe { ... }` blocks (M21A memory intrinsics).
    unsafe_depth: usize,
    /// Compiler-injected extern name -> platform symbol (build-runtime only).
    extern_symbols: &'a HashMap<String, String>,
    /// Program-wide ordinal for non-capturing lambdas (M23C 26th slice).
    lambda_seq: &'a Cell<usize>,
    /// Raised lambda and monomorphised functions, appended after the enclosing
    /// function in depth-first order.
    pending: Vec<MirFunction>,
    /// Rigid generic parameter -> concrete MIR type substitution for the
    /// function being lowered (M23C 27th slice).
    generic_subst: HashMap<String, MirTy>,
    /// By-value array parameters in declaration order (v0.5 M23C 44th slice).
    /// `install_params` clones one 16-byte shell per array parameter, so the
    /// callee owns it and releases it at every function exit.
    param_shells: Vec<(String, SlotId)>,
    /// Shared specialisation registry (M23C 27th slice).
    mono: &'a MonoState,
    /// Suppress nested-escape marking while `lower_place` resolves a field
    /// path address; a failed replacement re-marks the root in `lower_assign`
    /// (v0.5 M23C 54th slice).
    suppress_nested_escape: bool,
    /// Capture the outer temporary `Option`/`Result` enum block while lowering
    /// a discarded payload extraction in an expression statement (v0.5 M23C
    /// 74th slice). Only enabled for the top-level expression of `Stmt::Expr`.
    capture_payload_enum: bool,
    /// The outer temporary enum block register captured by the last payload
    /// extraction while `capture_payload_enum` is set.
    captured_payload_enum: Option<VReg>,
    /// Owned `String` locals that may be aliased somewhere in the function
    /// body; their reassignment keeps the old value (leak-safe) because a
    /// later alias can outlive a loop back-edge (v0.6.16).
    string_prescan_escaped: HashSet<String>,
    /// Nesting depth of `return` expression lowering (v0.6.18). Inside a
    /// return expression an owned `String` local is not marked escaped
    /// stickily: its slot is recorded in `return_skip_slots` so only this
    /// return skips releasing it (transfer or alias hand-off), leaving later
    /// reassignments in the same function free to release old values.
    return_escape_depth: usize,
    /// Owned `String` local slots referenced by the current `return`
    /// expression in an aliasing position; `release_strings_for_return` skips
    /// them (v0.6.18).
    return_skip_slots: Vec<SlotId>,
}

#[allow(clippy::too_many_arguments)]
fn lower_function(
    program: &Program,
    table: &TypeTable,
    decls: &DeclInfo,
    self_type: Option<&str>,
    function: &FnDecl,
    extern_symbols: &HashMap<String, String>,
    module: &mut MirProgram,
    diagnostics: &mut Vec<Diagnostic>,
    lambda_seq: &Cell<usize>,
    mono: &MonoState,
    generic_subst: HashMap<String, MirTy>,
    // Trait type arguments applied to a default method body (v0.5 M23C 35th
    // slice), resolved after the lowerer exists.
    trait_subst: &[(String, TypeExpr)],
    symbol_override: Option<String>,
) {
    let _ = program;

    let symbol = symbol_override.unwrap_or_else(|| match self_type {
        Some(type_name) => format!("tess_m_{}_{}", sanitize(type_name), function.name.name),
        None => format!("tess_fn_{}", function.name.name),
    });

    let mut lowerer = Lowerer {
        table,
        decls,
        self_type: self_type.map(str::to_string),
        current: 0,
        next_reg: 0,
        next_slot: 0,
        scopes: vec![HashMap::new()],
        scope_frames: Vec::new(),
        loops: Vec::new(),
        control_depths: Vec::new(),
        function: MirFunction {
            symbol: symbol.clone(),
            params: Vec::new(),
            ret: MirTy::Unit,
            blocks: vec![MirBlock {
                label: 0,
                instrs: Vec::new(),
                terminator: Terminator::Unreachable,
            }],
            locals: Vec::new(),
            span: function.span,
            export: matches!(function.visibility, Visibility::Public),
        },
        unsafe_depth: 0,
        extern_symbols,
        lambda_seq,
        pending: Vec::new(),
        generic_subst: generic_subst.clone(),
        param_shells: Vec::new(),
        mono,
        suppress_nested_escape: false,
        capture_payload_enum: false,
        string_prescan_escaped: HashSet::new(),
        return_escape_depth: 0,
        return_skip_slots: Vec::new(),
        captured_payload_enum: None,
    };

    // Default method bodies are checked once with `Self` as a rigid type;
    // substitute it with the concrete heap pointer per impl (v0.5 M23C 35th
    // slice). Harmless for ordinary methods, whose table types are already
    // concrete.
    if let Some(type_name) = self_type {
        // `Self` in an enum impl resolves to the enum type so method
        // receiver slots match (v0.5 M23C 111th/112th slices).
        let base = base_type_name(type_name);
        let base = base.rsplit("::").next().unwrap_or(base);
        let self_ty = if lowerer.decls.enums.contains_key(base) {
            MirTy::ptr(MirTy::Enum(type_name.to_string()))
        } else {
            MirTy::ptr(MirTy::Struct(type_name.to_string()))
        };
        lowerer
            .generic_subst
            .entry("Self".to_string())
            .or_insert(self_ty);
    }

    // Resolve trait type arguments before any signature/body type expression
    // (v0.5 M23C 35th slice). Arguments are sequential so `Wrap<T, [T]>`
    // resolves left to right.
    for (name, arg) in trait_subst {
        match lowerer.resolve_type_expr(arg) {
            Ok(ty) => {
                lowerer.generic_subst.insert(name.clone(), ty);
            }
            Err(message) => {
                diagnostics.push(Diagnostic::error("E4008", message, arg.span));
                return;
            }
        }
    }

    // Resolve the return type first.
    let ret = match lowerer.resolve_type_expr(&function.ret) {
        Ok(ret) => ret,
        Err(message) => {
            diagnostics.push(Diagnostic::error("E4008", message, function.ret.span));
            return;
        }
    };
    lowerer.function.ret = ret;

    if let Err(diagnostic) = lowerer.install_params(&function.params, self_type, true) {
        diagnostics.push(diagnostic);
        return;
    }
    lowerer.emit(MirInstr::SourceLoc {
        span: function.span,
    });

    if let Err(diagnostic) = lowerer.lower_block(&function.body, true) {
        diagnostics.push(diagnostic);
        return;
    }

    // The body may simply fall off the end. `Unit` functions get an implicit
    // `return;`; value-returning functions without a `return` keep the
    // `unreachable` terminator (the checker reports the missing return).
    if !lowerer.is_terminated() && lowerer.function.ret == MirTy::Unit {
        lowerer.release_param_shells(None);
        lowerer.terminate(Terminator::Return(None));
    }

    // Raised lambdas follow their enclosing function in depth-first order, so
    // the `.mir` string pool and the assembly stay deterministic (M23C 26th
    // slice).
    let pending = std::mem::take(&mut lowerer.pending);
    module.functions.push(lowerer.function);
    module.functions.extend(pending);
}

/// Lower one root-module `test` block into `tess_test_<index>` (v0.5 M22C).
///
/// Test bodies are ordinary blocks: parameters are absent, the return type is
/// `Unit`, and the function is not exported. The index is the block's position
/// among root `Decl::Test` declarations, matching the CLI's TAP/JSON order and
/// the `argv[1]` case selector in the backend test wrapper.
#[allow(clippy::too_many_arguments)]
fn lower_test(
    program: &Program,
    table: &TypeTable,
    decls: &DeclInfo,
    index: usize,
    test: &TestDecl,
    extern_symbols: &HashMap<String, String>,
    module: &mut MirProgram,
    diagnostics: &mut Vec<Diagnostic>,
    lambda_seq: &Cell<usize>,
    mono: &MonoState,
) {
    let _ = program;
    let mut lowerer = Lowerer {
        table,
        decls,
        self_type: None,
        current: 0,
        next_reg: 0,
        next_slot: 0,
        scopes: vec![HashMap::new()],
        scope_frames: Vec::new(),
        loops: Vec::new(),
        control_depths: Vec::new(),
        function: MirFunction {
            symbol: format!("tess_test_{index}"),
            params: Vec::new(),
            ret: MirTy::Unit,
            blocks: vec![MirBlock {
                label: 0,
                instrs: Vec::new(),
                terminator: Terminator::Unreachable,
            }],
            locals: Vec::new(),
            span: test.span,
            export: false,
        },
        unsafe_depth: 0,
        extern_symbols,
        lambda_seq,
        pending: Vec::new(),
        generic_subst: HashMap::new(),
        param_shells: Vec::new(),
        mono,
        suppress_nested_escape: false,
        capture_payload_enum: false,
        string_prescan_escaped: HashSet::new(),
        return_escape_depth: 0,
        return_skip_slots: Vec::new(),
        captured_payload_enum: None,
    };
    lowerer.emit(MirInstr::SourceLoc { span: test.span });

    if let Err(diagnostic) = lowerer.lower_block(&test.body, true) {
        diagnostics.push(diagnostic);
        return;
    }
    if !lowerer.is_terminated() {
        lowerer.terminate(Terminator::Return(None));
    }
    let pending = std::mem::take(&mut lowerer.pending);
    module.functions.push(lowerer.function);
    module.functions.extend(pending);
}

// ---------------------------------------------------------------------------
// Generic-function monomorphisation helpers (M23C 27th slice)
// ---------------------------------------------------------------------------

/// Split a canonical MIR type argument list (`Option<a,b>`) at top-level
/// commas.
fn split_mir_args(text: &str) -> Option<Vec<&str>> {
    if text.is_empty() {
        return Some(Vec::new());
    }
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (index, ch) in text.char_indices() {
        match ch {
            '<' | '[' | '(' => depth += 1,
            '>' | ']' | ')' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(text[start..index].trim());
                start = index + 1;
            }
            _ => {}
        }
    }
    if depth != 0 {
        return None;
    }
    parts.push(text[start..].trim());
    Some(parts)
}

/// Parse the canonical instantiated arguments of a struct/enum name such as
/// `Option<ptr<struct<Report>>>`.
fn canonical_type_args(name: &str) -> Option<Vec<MirTy>> {
    let open = name.find('<')?;
    let rest = name.get(open + 1..)?;
    let inner = rest.strip_suffix('>')?;
    split_mir_args(inner)?
        .iter()
        .map(|part| parse_mir_ty_text(part))
        .collect()
}

/// Parse a MIR type printed by [`MirTy`]'s `Display` implementation.
fn parse_mir_ty_text(text: &str) -> Option<MirTy> {
    let text = text.trim();
    match text {
        "unit" => return Some(MirTy::Unit),
        "bool" => return Some(MirTy::Bool),
        "char" => return Some(MirTy::Char),
        "i8" => return Some(MirTy::I8),
        "i16" => return Some(MirTy::I16),
        "i32" => return Some(MirTy::I32),
        "i64" => return Some(MirTy::I64),
        "u8" => return Some(MirTy::U8),
        "u16" => return Some(MirTy::U16),
        "u32" => return Some(MirTy::U32),
        "u64" => return Some(MirTy::U64),
        "f32" => return Some(MirTy::F32),
        "f64" => return Some(MirTy::F64),
        "string" => return Some(MirTy::String),
        _ => {}
    }
    if let Some(inner) = text.strip_prefix("ptr<").and_then(|t| t.strip_suffix('>')) {
        return Some(MirTy::ptr(parse_mir_ty_text(inner)?));
    }
    if let Some(inner) = text.strip_prefix("struct<").and_then(|t| t.strip_suffix('>')) {
        return Some(MirTy::Struct(inner.to_string()));
    }
    if let Some(inner) = text.strip_prefix("enum<").and_then(|t| t.strip_suffix('>')) {
        return Some(MirTy::Enum(inner.to_string()));
    }
    if let Some(inner) = text.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
        let parts = split_mir_args(inner)?;
        match parts.as_slice() {
            [elem] => return Some(MirTy::Array(Box::new(parse_mir_ty_text(elem)?))),
            [elem, len] => {
                return Some(MirTy::ArrayN(
                    Box::new(parse_mir_ty_text(elem)?),
                    len.parse().ok()?,
                ))
            }
            _ => return None,
        }
    }
    if let Some(inner) = text.strip_prefix("fnptr(") {
        let (params, ret) = inner.split_once(") -> ")?;
        let params = split_mir_args(params)?
            .iter()
            .map(|part| parse_mir_ty_text(part))
            .collect::<Option<Vec<_>>>()?;
        return Some(MirTy::FnPtr(params, Box::new(parse_mir_ty_text(ret)?)));
    }
    None
}

/// `true` when the declared type mentions one of `generics`.
fn type_expr_uses_generic(ty: &TypeExpr, generics: &HashSet<String>) -> bool {
    match &ty.kind {
        TypeExprKind::Path { path, args } => {
            (path.segments.len() == 1
                && args.is_empty()
                && generics.contains(&path.segments[0].name))
                || args.iter().any(|arg| type_expr_uses_generic(arg, generics))
        }
        TypeExprKind::Array { elem, .. } => type_expr_uses_generic(elem, generics),
        TypeExprKind::Ref { ty, .. } => type_expr_uses_generic(ty, generics),
        TypeExprKind::Fn { params, ret } => {
            params.iter().any(|param| type_expr_uses_generic(param, generics))
                || type_expr_uses_generic(ret, generics)
        }
        TypeExprKind::Option(inner) => type_expr_uses_generic(inner, generics),
        TypeExprKind::Unit | TypeExprKind::Error => false,
    }
}

/// Structurally unify a declared parameter type with the concrete argument
/// type, extending `subst` with rigid generic parameters (M23C 27th slice).
fn unify_type_expr(
    ty: &TypeExpr,
    actual: &MirTy,
    generics: &HashSet<String>,
    subst: &mut HashMap<String, MirTy>,
) -> bool {
    match &ty.kind {
        TypeExprKind::Path {
            path,
            args: decl_args,
        } => {
            if path.segments.len() == 1 && decl_args.is_empty() {
                let name = &path.segments[0].name;
                if generics.contains(name) {
                    return match subst.get(name) {
                        Some(bound) => bound == actual,
                        None => {
                            subst.insert(name.clone(), actual.clone());
                            true
                        }
                    };
                }
            }
            let Some(actual_name) = (match actual {
                MirTy::Ptr(inner) => match inner.as_ref() {
                    MirTy::Struct(name) | MirTy::Enum(name) => Some(name.clone()),
                    _ => None,
                },
                _ => None,
            }) else {
                // A non-generic leaf declaration type only needs to be a
                // plausible match; the checker already validated the call.
                return !decl_args
                    .iter()
                    .any(|arg| type_expr_uses_generic(arg, generics));
            };
            let Some(actual_args) = canonical_type_args(&actual_name) else {
                return !decl_args
                    .iter()
                    .any(|arg| type_expr_uses_generic(arg, generics));
            };
            for (index, arg) in decl_args.iter().enumerate() {
                if !type_expr_uses_generic(arg, generics) {
                    continue;
                }
                let Some(actual_arg) = actual_args.get(index) else {
                    return false;
                };
                if !unify_type_expr(arg, actual_arg, generics, subst) {
                    return false;
                }
            }
            true
        }
        TypeExprKind::Array { elem, len } => match actual {
            MirTy::Ptr(inner) => match inner.as_ref() {
                MirTy::Array(actual_elem) if len.is_none() => {
                    unify_type_expr(elem, actual_elem, generics, subst)
                }
                MirTy::ArrayN(actual_elem, _) if len.is_some() => {
                    unify_type_expr(elem, actual_elem, generics, subst)
                }
                _ => false,
            },
            _ => false,
        },
        TypeExprKind::Ref { ty, .. } => match actual {
            MirTy::Ptr(inner) => unify_type_expr(ty, inner, generics, subst),
            _ => false,
        },
        TypeExprKind::Fn { params, ret } => match actual {
            MirTy::FnPtr(actual_params, actual_ret) => {
                params.len() == actual_params.len()
                    && params
                        .iter()
                        .zip(actual_params.iter())
                        .all(|(param, actual)| {
                            unify_type_expr(param, actual, generics, subst)
                        })
                    && unify_type_expr(ret, actual_ret, generics, subst)
            }
            _ => false,
        },
        TypeExprKind::Option(inner) => match actual {
            MirTy::Ptr(boxed) => match boxed.as_ref() {
                MirTy::Enum(name) if name.starts_with("Option<") => {
                    match canonical_type_args(name).and_then(|args| args.first().cloned()) {
                        Some(actual_inner) => {
                            unify_type_expr(inner, &actual_inner, generics, subst)
                        }
                        None => false,
                    }
                }
                _ => false,
            },
            _ => false,
        },
        TypeExprKind::Unit => matches!(actual, MirTy::Unit),
        TypeExprKind::Error => false,
    }
}

/// Infer a generic function's type arguments from its arguments' concrete
/// types. Returns `None` when a parameter remains unresolved.
fn infer_generic_subst(
    function: &FnDecl,
    arg_tys: &[MirTy],
) -> Option<HashMap<String, MirTy>> {
    let generics = function.generics.as_ref()?;
    let names: HashSet<String> = generics
        .params
        .iter()
        .map(|param| param.name.name.clone())
        .collect();
    if function.params.len() != arg_tys.len() {
        return None;
    }
    let mut subst = HashMap::new();
    for (param, actual) in function.params.iter().zip(arg_tys.iter()) {
        let Some(declared) = &param.ty else {
            continue;
        };
        if !unify_type_expr(declared, actual, &names, &mut subst) {
            return None;
        }
    }
    if names.iter().any(|name| !subst.contains_key(name)) {
        return None;
    }
    Some(subst)
}

/// Infer a generic `impl` method's type arguments (M23C 33rd slice).
///
/// The receiver is passed separately, so the leading `self` parameter is
/// skipped. When a type argument is left unresolved by the arguments, the
/// call's static result type is used as one final unification hint, mirroring
/// the checker's contextual inference. Returns `None` when an argument type is
/// unknown or a type argument remains unresolved, so lowering fails closed.
fn infer_generic_method_subst(
    function: &FnDecl,
    arg_tys: &[Option<MirTy>],
    ret_ty: Option<&MirTy>,
) -> Option<HashMap<String, MirTy>> {
    let generics = function.generics.as_ref()?;
    let names: HashSet<String> = generics
        .params
        .iter()
        .map(|param| param.name.name.clone())
        .collect();
    let start = usize::from(
        function
            .params
            .first()
            .map(|param| param.name.name == "self")
            .unwrap_or(false),
    );
    let rest = &function.params[start..];
    if rest.len() != arg_tys.len() {
        return None;
    }
    let mut subst = HashMap::new();
    for (param, actual) in rest.iter().zip(arg_tys.iter()) {
        let Some(actual) = actual else {
            return None;
        };
        let Some(declared) = &param.ty else {
            continue;
        };
        if !unify_type_expr(declared, actual, &names, &mut subst) {
            return None;
        }
    }
    if names.iter().any(|name| !subst.contains_key(name)) {
        if let Some(ret) = ret_ty {
            let _ = unify_type_expr(&function.ret, ret, &names, &mut subst);
        }
    }
    if names.iter().any(|name| !subst.contains_key(name)) {
        return None;
    }
    Some(subst)
}

impl<'a> Lowerer<'a> {
    /// Create a nested lowerer that shares this function's declaration and
    /// monomorphisation state (M23C 27th slice).
    fn child_lowerer(
        &self,
        symbol: String,
        span: Span,
        subst: HashMap<String, MirTy>,
    ) -> Lowerer<'a> {
        Lowerer {
            table: self.table,
            decls: self.decls,
            self_type: None,
            current: 0,
            next_reg: 0,
            next_slot: 0,
            scopes: vec![HashMap::new()],
            scope_frames: Vec::new(),
            loops: Vec::new(),
            control_depths: Vec::new(),
            function: MirFunction {
                symbol,
                params: Vec::new(),
                ret: MirTy::Unit,
                blocks: vec![MirBlock {
                    label: 0,
                    instrs: Vec::new(),
                    terminator: Terminator::Unreachable,
                }],
                locals: Vec::new(),
                span,
                export: false,
            },
            unsafe_depth: 0,
            extern_symbols: self.extern_symbols,
            lambda_seq: self.lambda_seq,
            pending: Vec::new(),
            generic_subst: subst,
            param_shells: Vec::new(),
            mono: self.mono,
            suppress_nested_escape: false,
            capture_payload_enum: false,
            string_prescan_escaped: HashSet::new(),
            return_escape_depth: 0,
            return_skip_slots: Vec::new(),
            captured_payload_enum: None,
        }
    }

    /// Lower one specialization of `function` and queue it after the caller in
    /// depth-first order (M23C 27th slice). Repeated specializations reuse the
    /// symbol registered by the first call site.
    fn instantiate_generic(
        &mut self,
        function: &FnDecl,
        subst: HashMap<String, MirTy>,
        span: Span,
    ) -> Result<String, Diagnostic> {
        let generics = function
            .generics
            .as_ref()
            .map(|generics| {
                generics
                    .params
                    .iter()
                    .map(|param| param.name.name.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut parts = Vec::with_capacity(generics.len());
        for name in &generics {
            let Some(concrete) = subst.get(name) else {
                return Err(Diagnostic::error(
                    "E4008",
                    format!(
                        "cannot infer type argument `{name}` for generic function `{}`",
                        function.name.name
                    ),
                    span,
                ));
            };
            parts.push(sanitize(&concrete.to_string()));
        }
        let symbol = if parts.is_empty() {
            format!("tess_fn_{}", function.name.name)
        } else {
            format!(
                "tess_fn_{}__{}",
                function.name.name,
                parts.join("_")
            )
        };
        {
            let mut registry = self.mono.symbols.borrow_mut();
            if registry.contains_key(&symbol) {
                return Ok(symbol);
            }
            // Register before lowering the body so recursive specializations
            // terminate.
            registry.insert(symbol.clone(), symbol.clone());
        }

        let mut child = self.child_lowerer(symbol.clone(), function.span, subst);
        let ret = child
            .resolve_type_expr(&function.ret)
            .map_err(|message| Diagnostic::error("E4008", message, function.ret.span))?;
        child.function.ret = ret;
        child.install_params(&function.params, None, true)?;
        child.emit(MirInstr::SourceLoc {
            span: function.span,
        });
        child.lower_block(&function.body, true)?;
        if !child.is_terminated() && child.function.ret == MirTy::Unit {
            child.release_param_shells(None);
            child.terminate(Terminator::Return(None));
        }
        let nested = std::mem::take(&mut child.pending);
        self.pending.push(child.function);
        self.pending.extend(nested);
        Ok(symbol)
    }

    /// Lower one specialization of a generic `impl` method and queue it after
    /// the caller in depth-first order (M23C 33rd slice). Symbols keep the
    /// non-generic `tess_m_<Type>_<method>` prefix and append
    /// `__<concrete types>` in declaration order, so non-generic methods and
    /// every existing emission stay byte-identical.
    fn instantiate_generic_method(
        &mut self,
        type_name: &str,
        function: &FnDecl,
        subst: HashMap<String, MirTy>,
        span: Span,
    ) -> Result<String, Diagnostic> {
        let generics = function
            .generics
            .as_ref()
            .map(|generics| {
                generics
                    .params
                    .iter()
                    .map(|param| param.name.name.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut parts = Vec::with_capacity(generics.len());
        for name in &generics {
            let Some(concrete) = subst.get(name) else {
                return Err(Diagnostic::error(
                    "E4008",
                    format!(
                        "cannot infer type argument `{name}` for generic method `{}`",
                        function.name.name
                    ),
                    span,
                ));
            };
            parts.push(sanitize(&concrete.to_string()));
        }
        let prefix = format!(
            "tess_m_{}_{}",
            sanitize(type_name),
            function.name.name
        );
        let symbol = if parts.is_empty() {
            prefix
        } else {
            format!("{prefix}__{}", parts.join("_"))
        };
        {
            let mut registry = self.mono.symbols.borrow_mut();
            if registry.contains_key(&symbol) {
                return Ok(symbol);
            }
            // Register before lowering the body so recursive specializations
            // terminate.
            registry.insert(symbol.clone(), symbol.clone());
        }

        let mut child = self.child_lowerer(symbol.clone(), function.span, subst);
        // `Self` inside the method body resolves through this owner name.
        child.self_type = Some(type_name.to_string());
        let ret = child
            .resolve_type_expr(&function.ret)
            .map_err(|message| Diagnostic::error("E4008", message, function.ret.span))?;
        child.function.ret = ret;
        child.install_params(&function.params, Some(type_name), true)?;
        child.emit(MirInstr::SourceLoc {
            span: function.span,
        });
        child.lower_block(&function.body, true)?;
        if !child.is_terminated() && child.function.ret == MirTy::Unit {
            child.release_param_shells(None);
            child.terminate(Terminator::Return(None));
        }
        let nested = std::mem::take(&mut child.pending);
        self.pending.push(child.function);
        self.pending.extend(nested);
        Ok(symbol)
    }

    /// Bind impl-level parameters (`T` in `impl<T> Box<T>`) by structurally
    /// matching the declared self-type pattern against the resolved MIR
    /// receiver type. Used when the receiver's AST type is a rigid `Self`
    /// (trait default method bodies) so the already-resolved MIR receiver
    /// drives impl-argument binding (v0.5 M23C 36th slice).
    fn bind_impl_type_mir(
        &self,
        pattern: &TypeExpr,
        actual: &MirTy,
        generics: &[String],
        subst: &mut HashMap<String, MirTy>,
    ) -> bool {
        match &pattern.kind {
            TypeExprKind::Path { path, args } if args.is_empty() && path.segments.len() == 1 => {
                let name = &path.segments[0].name;
                if generics.iter().any(|generic| generic == name) {
                    return match subst.get(name) {
                        Some(bound) => bound == actual,
                        None => {
                            subst.insert(name.clone(), actual.clone());
                            true
                        }
                    };
                }
                match self.resolve_type_expr_subst(pattern, subst) {
                    Ok(expected) => expected == *actual,
                    Err(_) => false,
                }
            }
            TypeExprKind::Path { path, args } => {
                let MirTy::Ptr(inner) = actual else {
                    return false;
                };
                let actual_name = match inner.as_ref() {
                    MirTy::Struct(name) | MirTy::Enum(name) => name,
                    _ => return false,
                };
                let Some(segment) = path.segments.last() else {
                    return false;
                };
                if segment.name != base_type_name(actual_name) {
                    return false;
                }
                let actual_args = canonical_type_args(actual_name).unwrap_or_default();
                args.len() == actual_args.len()
                    && args
                        .iter()
                        .zip(actual_args.iter())
                        .all(|(pattern, actual)| {
                            self.bind_impl_type_mir(pattern, actual, generics, subst)
                        })
            }
            TypeExprKind::Array { elem, .. } => match actual {
                MirTy::Ptr(inner) => match inner.as_ref() {
                    MirTy::Array(actual_elem) | MirTy::ArrayN(actual_elem, _) => {
                        self.bind_impl_type_mir(elem, actual_elem, generics, subst)
                    }
                    _ => false,
                },
                _ => false,
            },
            TypeExprKind::Ref { ty, .. } => match actual {
                MirTy::Ptr(inner) => self.bind_impl_type_mir(ty, inner, generics, subst),
                _ => false,
            },
            TypeExprKind::Option(inner) => match actual {
                MirTy::Ptr(inner_ty) => match inner_ty.as_ref() {
                    MirTy::Enum(name) if name.starts_with("Option<") => {
                        match canonical_type_args(name).and_then(|args| args.first().cloned()) {
                            Some(actual_inner) => {
                                self.bind_impl_type_mir(inner, &actual_inner, generics, subst)
                            }
                            None => false,
                        }
                    }
                    _ => false,
                },
                _ => false,
            },
            TypeExprKind::Fn { params, ret } => match actual {
                MirTy::FnPtr(actual_params, actual_ret) => {
                    params.len() == actual_params.len()
                        && params.iter().zip(actual_params.iter()).all(|(p, a)| {
                            self.bind_impl_type_mir(p, a, generics, subst)
                        })
                        && self.bind_impl_type_mir(ret, actual_ret, generics, subst)
                }
                _ => false,
            },
            TypeExprKind::Unit => matches!(actual, MirTy::Unit),
            TypeExprKind::Error => true,
        }
    }

    /// Infer impl-level *and* method-level type arguments from the concrete
    /// argument types (static form) or method-level arguments only
    /// (`impl_generics` empty, instance form), falling back to the call's
    /// static result type.
    fn infer_impl_method_subst(
        function: &FnDecl,
        impl_generics: &[String],
        // Impl parameters already bound by the receiver (v0.5 M23C 36th
        // slice); empty for static calls.
        initial: &HashMap<String, MirTy>,
        arg_tys: &[Option<MirTy>],
        ret_ty: Option<&MirTy>,
    ) -> Option<HashMap<String, MirTy>> {
        let mut names: HashSet<String> = impl_generics.iter().cloned().collect();
        if let Some(generics) = &function.generics {
            for param in &generics.params {
                names.insert(param.name.name.clone());
            }
        }
        let start = usize::from(
            function
                .params
                .first()
                .map(|param| param.name.name == "self")
                .unwrap_or(false),
        );
        let rest = &function.params[start..];
        if rest.len() != arg_tys.len() {
            return None;
        }
        let mut subst = initial.clone();
        for (param, actual) in rest.iter().zip(arg_tys.iter()) {
            let Some(actual) = actual else {
                continue;
            };
            let Some(declared) = &param.ty else {
                continue;
            };
            let _ = unify_type_expr(declared, actual, &names, &mut subst);
        }
        if names.iter().any(|name| !subst.contains_key(name)) {
            if let Some(ret) = ret_ty {
                let _ = unify_type_expr(&function.ret, ret, &names, &mut subst);
            }
        }
        if names.iter().any(|name| !subst.contains_key(name)) {
            return None;
        }
        Some(subst)
    }

    /// Lower one specialization of an impl-level generic method. The symbol is
    /// `tess_m_<base>_<method>__<impl args>_<method args>` (declaration order).
    fn instantiate_impl_generic_method(
        &mut self,
        base: &str,
        self_name: &str,
        function: &FnDecl,
        impl_generics: &[String],
        subst: HashMap<String, MirTy>,
        trait_subst: &[(String, TypeExpr)],
        span: Span,
    ) -> Result<String, Diagnostic> {
        let mut parts = Vec::new();
        for name in impl_generics {
            let Some(concrete) = subst.get(name) else {
                return Err(Diagnostic::error(
                    "E4008",
                    format!(
                        "cannot infer impl type argument `{name}` for generic method `{}`",
                        function.name.name
                    ),
                    span,
                ));
            };
            parts.push(sanitize(&concrete.to_string()));
        }
        if let Some(generics) = &function.generics {
            for param in &generics.params {
                let name = &param.name.name;
                let Some(concrete) = subst.get(name) else {
                    return Err(Diagnostic::error(
                        "E4008",
                        format!(
                            "cannot infer type argument `{name}` for generic method `{}`",
                            function.name.name
                        ),
                        span,
                    ));
                };
                parts.push(sanitize(&concrete.to_string()));
            }
        }
        let symbol = if parts.is_empty() {
            format!("tess_m_{}_{}", sanitize(base), function.name.name)
        } else {
            format!(
                "tess_m_{}_{}__{}",
                sanitize(base),
                function.name.name,
                parts.join("_")
            )
        };
        {
            let mut registry = self.mono.symbols.borrow_mut();
            if registry.contains_key(&symbol) {
                return Ok(symbol);
            }
            registry.insert(symbol.clone(), symbol.clone());
        }

        // Bind trait type parameters used by an omitted default method's body
        // to the concrete impl arguments (v0.5 M23C 36th slice). Arguments are
        // resolved sequentially so `Wrap<T, [T]>`-style headers resolve left to
        // right.
        let mut subst = subst;
        // Default method bodies are checked in trait context, so the
        // checker's type table reports `Self` as a rigid parameter. Resolve it
        // to the concrete self pointer for this specialization (v0.5 M23C 36th
        // slice; mirrors the eager path in `lower_function`).
        let self_base = base_type_name(self_name);
        let self_base = self_base.rsplit("::").next().unwrap_or(self_base);
        let self_ty = if self.decls.enums.contains_key(self_base) {
            MirTy::ptr(MirTy::Enum(self_name.to_string()))
        } else {
            MirTy::ptr(MirTy::Struct(self_name.to_string()))
        };
        subst
            .entry("Self".to_string())
            .or_insert(self_ty);
        for (name, arg) in trait_subst {
            let ty = self
                .resolve_type_expr_subst(arg, &subst)
                .map_err(|message| Diagnostic::error("E4008", message, arg.span))?;
            subst.insert(name.clone(), ty);
        }
        let mut child = self.child_lowerer(symbol.clone(), function.span, subst);
        child.self_type = Some(self_name.to_string());
        let ret = child
            .resolve_type_expr(&function.ret)
            .map_err(|message| Diagnostic::error("E4008", message, function.ret.span))?;
        child.function.ret = ret;
        child.install_params(&function.params, Some(self_name), true)?;
        child.emit(MirInstr::SourceLoc {
            span: function.span,
        });
        child.lower_block(&function.body, true)?;
        if !child.is_terminated() && child.function.ret == MirTy::Unit {
            child.release_param_shells(None);
            child.terminate(Terminator::Return(None));
        }
        let nested = std::mem::take(&mut child.pending);
        self.pending.push(child.function);
        self.pending.extend(nested);
        Ok(symbol)
    }

    // -- blocks ------------------------------------------------------------

    fn new_block(&mut self) -> BlockId {
        let id = self.function.blocks.len() as BlockId;
        self.function.blocks.push(MirBlock {
            label: id,
            instrs: Vec::new(),
            terminator: Terminator::Unreachable,
        });
        id
    }

    fn switch_to(&mut self, block: BlockId) {
        self.current = block as usize;
    }

    fn emit(&mut self, instr: MirInstr) {
        self.function.blocks[self.current].instrs.push(instr);
    }

    fn terminate(&mut self, terminator: Terminator) {
        self.function.blocks[self.current].terminator = terminator;
    }

    fn is_terminated(&self) -> bool {
        !matches!(
            self.function.blocks[self.current].terminator,
            Terminator::Unreachable
        )
    }

    fn temp(&mut self) -> VReg {
        let reg = self.next_reg;
        self.next_reg += 1;
        reg
    }

    fn alloc_slot(&mut self, ty: MirTy, name: String) -> SlotId {
        self.alloc_slot_with(ty, name, false)
    }

    /// Allocate a slot for a source-level binding that should appear in DWARF
    /// (v0.5 M22V). Parameters are described from `MirParam` instead, and
    /// lowering temporaries stay out of the debug info.
    fn alloc_user_slot(&mut self, ty: MirTy, name: String) -> SlotId {
        self.alloc_slot_with(ty, name, true)
    }

    fn alloc_slot_with(&mut self, ty: MirTy, name: String, debug: bool) -> SlotId {
        let slot = self.next_slot;
        self.next_slot += 1;
        let index = self.function.locals.len();
        self.function.locals.push(MirLocal {
            slot,
            ty,
            name,
            debug,
            scope: None,
        });
        if debug {
            if let Some(frame) = self.scope_frames.last_mut() {
                frame.locals.push(index);
            }
        }
        slot
    }

    /// `(block, instruction)` position used by `.tessdbgscope` (v0.5 M22W).
    fn pos(&self) -> (BlockId, u32) {
        (
            self.current as BlockId,
            self.function.blocks[self.current].instrs.len() as u32,
        )
    }

    fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
        self.scope_frames.push(ScopeFrame {
            start: self.pos(),
            locals: Vec::new(),
            maps: Vec::new(),
            aggs: Vec::new(),
            strings: Vec::new(),
        });
    }

    /// Pop the innermost lexical scope and record the scope range on every
    /// user local allocated inside it (v0.5 M22W). The outermost frame is the
    /// function body; its locals stay function-wide and keep their expression
    /// locations.
    fn pop_scope(&mut self) {
        let frame = self.scope_frames.pop();
        self.scopes.pop();
        // A terminated block (early return/break/continue) must not receive
        // trailing instructions; those paths release their map locals before
        // jumping (v0.5 M23C thirty-seventh slice).
        if let Some(frame) = &frame {
            if !self.is_terminated() {
                let strings = frame.strings.clone();
                self.release_frame_strings(&strings);
                let aggs = frame.aggs.clone();
                self.release_frame_aggs(&aggs);
                self.release_frame_maps(&frame.maps);
            }
        }
        if self.scope_frames.is_empty() {
            return;
        }
        let Some(frame) = frame else {
            return;
        };
        let end = self.pos();
        for index in frame.locals {
            if let Some(local) = self.function.locals.get_mut(index) {
                local.scope = Some(crate::mir::DebugScope {
                    start_block: frame.start.0,
                    start_instr: frame.start.1,
                    end_block: end.0,
                    end_instr: end.1,
                });
            }
        }
    }

    fn emit_stack_addr(&mut self, slot: SlotId, ty: MirTy, _span: Span) -> VReg {
        let dst = self.temp();
        self.emit(MirInstr::StackAddr {
            dst,
            ty: MirTy::ptr(ty),
            slot,
        });
        dst
    }

    fn lookup_var(&self, name: &str) -> Option<&VarInfo> {
        self.scopes.iter().rev().find_map(|scope| scope.get(name))
    }

    fn lookup_var_mut(&mut self, name: &str) -> Option<&mut VarInfo> {
        self.scopes
            .iter_mut()
            .rev()
            .find_map(|scope| scope.get_mut(name))
    }

    /// `(slot, type, aggregate ownership)` of a local binding, used when a
    /// reassignment must release the previous aggregate owners.
    fn lookup_agg_var(
        &self,
        name: &str,
    ) -> Option<(SlotId, MirTy, AggKind, bool, bool, bool)> {
        self.lookup_var(name).map(|info| {
            (
                info.slot,
                info.ty.clone(),
                info.agg.clone(),
                info.escaped,
                info.owned_obj,
                info.owned_shell,
            )
        })
    }

    /// Nested object slots and their escape flag currently recorded for the
    /// aggregate binding at `slot` (v0.5 M23C 52nd slice). Used when a
    /// whole-value reassignment must release the previous binding's nested
    /// tree before overwriting it.
    fn agg_nested_state(&self, slot: SlotId) -> (Vec<OwnedNestedSlot>, bool) {
        for frame in self.scope_frames.iter().rev() {
            if let Some(binding) = frame.aggs.iter().find(|b| b.slot == slot) {
                return (binding.nested_slots.clone(), binding.nested_escaped);
            }
        }
        (Vec::new(), false)
    }

    /// Nested object slots plus escape flags recorded for the aggregate
    /// binding at `slot` (v0.5 M23C 53rd slice). Returns `None` when the slot
    /// has no aggregate binding.
    fn agg_binding_state(
        &self,
        slot: SlotId,
    ) -> Option<(Vec<OwnedNestedSlot>, bool, bool)> {
        for frame in self.scope_frames.iter().rev() {
            if let Some(binding) = frame.aggs.iter().find(|b| b.slot == slot) {
                return Some((
                    binding.nested_slots.clone(),
                    binding.nested_escaped,
                    binding.escaped,
                ));
            }
        }
        None
    }

    /// Replace the nested object slots of a struct field assignment
    /// `root.a.b = <fresh constructor>` (v0.5 M23C 53rd/54th slices). Releases
    /// the old slot subtree in post-order, removes those slot entries, registers
    /// the replaced field itself and appends the new initializer's slots under
    /// that field slot. Returns `false` when the assignment must stay leak-safe
    /// (borrowed right-hand side, escaped tree, outer control-flow binding,
    /// missing parent slot chain, ...).
    fn try_replace_nested_field(
        &mut self,
        receiver: &Expr,
        field_name: &str,
        field_ty: &MirTy,
        addr: VReg,
        init: &Expr,
    ) -> bool {
        if !self.fresh_object_expr(init) || !self.is_object_value(field_ty) {
            return false;
        }
        let Some((name, mut path)) = field_path_name(receiver) else {
            return false;
        };
        path.push(field_name.to_string());
        let Some(info) = self.lookup_var(&name) else {
            return false;
        };
        let owned_obj = info.owned_obj;
        let info_ty = info.ty.clone();
        let root_slot = info.slot;
        if !owned_obj || !self.is_struct_value(&info_ty) {
            return false;
        }
        if self.binding_is_outer(&name) {
            return false;
        }
        let Some((old_slots, nested_escaped, escaped)) =
            self.agg_binding_state(root_slot)
        else {
            return false;
        };
        if nested_escaped || escaped {
            return false;
        }
        let mut steps: Vec<(i64, MirTy)> = Vec::new();
        let mut cur_ty = info_ty.clone();
        for segment in &path {
            if !self.is_struct_value(&cur_ty) {
                return false;
            }
            let MirTy::Ptr(inner) = &cur_ty else {
                return false;
            };
            let MirTy::Struct(type_name) = inner.as_ref() else {
                return false;
            };
            let type_name = type_name.clone();
            let Some(offset) = self.decls.field_offset(&type_name, segment)
            else {
                return false;
            };
            let subst = self.field_subst_name(&type_name);
            let Some(field_expr) = self.decls.field_type(&type_name, segment)
            else {
                return false;
            };
            let Ok(step_ty) = self.resolve_type_expr_subst(field_expr, &subst)
            else {
                return false;
            };
            steps.push((offset, step_ty.clone()));
            cur_ty = step_ty;
        }
        let Some((last_offset, _)) = steps.last().cloned() else {
            return false;
        };
        let last_ty = field_ty.clone();
        let mut parent_slot: i32 = -1;
        for (offset, _) in steps.iter().take(steps.len() - 1) {
            let Some(index) = old_slots.iter().position(|slot| {
                slot.parent == parent_slot
                    && slot.offset == *offset
                    && slot.index == 0
            }) else {
                return false;
            };
            parent_slot = index as i32;
        }
        let old_index = old_slots.iter().position(|slot| {
            slot.parent == parent_slot && slot.offset == last_offset && slot.index == 0
        });
        if let Some(slot_index) = old_index {
            let old_ty = old_slots[slot_index].ty.clone();
            let old_value = self.temp();
            self.emit(MirInstr::Load {
                dst: old_value,
                ty: old_ty.clone(),
                ptr: addr,
            });
            self.release_nested_object(
                old_value,
                &old_ty,
                slot_index as i32,
                &old_slots,
            );
        }
        let mut removed = vec![false; old_slots.len()];
        if let Some(slot_index) = old_index {
            removed[slot_index] = true;
            for index in 0..old_slots.len() {
                let parent = old_slots[index].parent;
                if parent >= 0 && removed[parent as usize] {
                    removed[index] = true;
                }
            }
        }
        let mut remap = vec![usize::MAX; old_slots.len()];
        let mut next_slots = Vec::new();
        for (index, slot) in old_slots.iter().enumerate() {
            if removed[index] {
                continue;
            }
            let mut slot = slot.clone();
            if slot.parent >= 0 {
                slot.parent = remap[slot.parent as usize] as i32;
            }
            remap[index] = next_slots.len();
            next_slots.push(slot);
        }
        // Register the replaced field itself as an owned nested object slot,
        // then hang the fresh initializer's own slots below it (v0.5 M23C
        // 54th slice).
        let self_parent = if parent_slot >= 0 {
            remap[parent_slot as usize] as i32
        } else {
            -1
        };
        let self_index = next_slots.len() as i32;
        next_slots.push(OwnedNestedSlot {
            parent: self_parent,
            offset: last_offset,
            index: 0,
            ty: last_ty.clone(),
        });
        let fresh = self.owned_nested_slots(init, &last_ty);
        let fresh_base = self_index + 1;
        for mut slot in fresh.slots {
            slot.parent = if slot.parent >= 0 {
                fresh_base + slot.parent
            } else {
                self_index
            };
            next_slots.push(slot);
        }
        if let Some(info) = self.lookup_var_mut(&name) {
            info.nested_owned = !next_slots.is_empty();
        }
        for frame in self.scope_frames.iter_mut().rev() {
            if let Some(binding) =
                frame.aggs.iter_mut().find(|binding| binding.slot == root_slot)
            {
                binding.nested_slots = next_slots;
                return true;
            }
        }
        false
    }

    /// Refresh the direct `Map` snapshot of a tracked struct binding after a
    /// field assignment `s.m = x` (v0.5 M23C thirty-eighth slice).
    fn update_struct_map_snapshot(
        &mut self,
        receiver: &Expr,
        field: &str,
        value: VReg,
        map_ty: &MirTy,
    ) -> bool {
        let ExprKind::Path(path) = &receiver.kind else {
            return false;
        };
        if path.segments.len() != 1 {
            return false;
        }
        let name = &path.segments[0].name;
        let Some(info) = self.lookup_var(name) else {
            return false;
        };
        let AggKind::Struct(snapshots) = &info.agg else {
            return false;
        };
        let Some((slot, slot_ty, escaped)) = snapshots
            .iter()
            .find(|snapshot| {
                snapshot.kind == LeafKind::Map
                    && snapshot.names.len() == 1
                    && snapshot.names[0] == field
            })
            .map(|snapshot| (snapshot.slot, snapshot.ty.clone(), snapshot.escaped))
        else {
            return false;
        };
        // A snapshot escaped through a field projection may still be aliased;
        // overwriting the field must not release its old map reference
        // (v0.5 M23C 63rd slice). The newly stored map becomes owned again.
        if !escaped {
            self.emit_map_release_slot(slot, &slot_ty);
        }
        let addr = self.emit_stack_addr(slot, map_ty.clone(), Span::default());
        self.emit(MirInstr::Store {
            ty: map_ty.clone(),
            ptr: addr,
            value,
        });
        let root_slot = self.lookup_var(name).map(|info| info.slot);
        if let Some(info) = self.lookup_var_mut(name) {
            if let AggKind::Struct(snapshots) = &mut info.agg {
                for snapshot in snapshots.iter_mut() {
                    if snapshot.slot == slot && snapshot.kind == LeafKind::Map {
                        snapshot.escaped = false;
                    }
                }
            }
        }
        if let Some(root_slot) = root_slot {
            for frame in self.scope_frames.iter_mut().rev() {
                if let Some(binding) =
                    frame.aggs.iter_mut().find(|b| b.slot == root_slot)
                {
                    for snapshot in binding.snapshots.iter_mut() {
                        if snapshot.slot == slot
                            && snapshot.kind == LeafKind::Map
                        {
                            snapshot.escaped = false;
                        }
                    }
                    break;
                }
            }
        }
        true
    }

    fn load_var(&mut self, name: &str, span: Span) -> Result<VReg, Diagnostic> {
        let Some(info) = self.lookup_var(name) else {
            return Err(Diagnostic::error(
                "E3001",
                format!("`{name}` is not defined in MIR lowering"),
                span,
            ));
        };
        let slot = info.slot;
        let ty = info.ty.clone();
        let addr = self.emit_stack_addr(slot, ty.clone(), span);
        let dst = self.temp();
        self.emit(MirInstr::Load { dst, ty, ptr: addr });
        Ok(dst)
    }

    /// Install function/lambda parameters: assign contiguous virtual registers
    /// (v0..vN), copy them into stack slots and bind them in the root scope.
    /// Returns the parameter types for `FnPtr` construction (M23C 26th slice).
    /// `own_shell` records by-value array parameters as owning their cloned
    /// 16-byte shell (v0.5 M23C 44th/68th slices). Ordinary functions, generic
    /// specialisations, impl methods and lambdas all pass `true`.
    fn install_params(
        &mut self,
        params: &[Param],
        self_type: Option<&str>,
        own_shell: bool,
    ) -> Result<Vec<MirTy>, Diagnostic> {
        let mut types = Vec::with_capacity(params.len());
        let mut parameters = Vec::with_capacity(params.len());
        for param in params {
            let ty = match &param.ty {
                Some(ty) => self
                    .resolve_type_expr(ty)
                    .map_err(|message| Diagnostic::error("E4008", message, ty.span))?,
                None => match self_type {
                    Some(name) => MirTy::ptr(MirTy::Struct(name.to_string())),
                    None => {
                        return Err(Diagnostic::error(
                            "E4008",
                            format!(
                                "parameter `{}` has no type in MIR lowering",
                                param.name.name
                            ),
                            param.span,
                        ))
                    }
                },
            };
            let reg = self.next_reg;
            self.next_reg += 1;
            self.function.params.push(MirParam {
                reg,
                ty: ty.clone(),
                name: param.name.name.clone(),
            });
            parameters.push((param.name.name.clone(), ty.clone(), reg, param.span));
            types.push(ty);
        }
        for (name, ty, reg, span) in parameters {
            let slot = self.alloc_slot(ty.clone(), name.clone());
            // Arrays are values: the callee gets its own shell so `push`/`set`
            // cannot change the caller's length or data (M24 third slice).
            let value = self.clone_array_value(reg, &ty);
            let addr = self.emit_stack_addr(slot, ty.clone(), span);
            self.emit(MirInstr::Store {
                ty: ty.clone(),
                ptr: addr,
                value,
            });
            // The callee owns the cloned shell and releases it at every exit
            // (v0.5 M23C 44th slice). `&[T]` (`ptr<ptr<[T]>>`) is a borrow and
            // stays unowned.
            let owned_shell = own_shell && self.is_array_value(&ty);
            if owned_shell {
                self.param_shells.push((name.clone(), slot));
            }
            self.scopes
                .last_mut()
                .expect("root scope")
                .insert(
                    name,
                    VarInfo {
                        slot,
                        ty,
                        owned_map: false,
                        agg: AggKind::None,
                        escaped: false,
                        owned_obj: false,
                        owned_shell,
                        nested_owned: false,
                        owned_str: false,
                    },
                );
        }
        Ok(types)
    }

    /// Lower a non-capturing lambda (M23C 26th slice).
    ///
    /// The lambda is raised to a top-level MIR function `tess_lambda_<n>` (the
    /// ordinal follows lowering order, matching the legacy self-hosted
    /// codegen) and the expression evaluates to that function's address. The
    /// child lowerer starts with an empty scope, so references to outer locals
    /// fail closed instead of silently miscompiling a closure.
    fn lower_lambda(
        &mut self,
        expr: &Expr,
        params: &[Param],
        ret: &TypeExpr,
        body: &Block,
    ) -> Result<VReg, Diagnostic> {
        let seq = self.lambda_seq.get();
        self.lambda_seq.set(seq + 1);
        let symbol = format!("tess_lambda_{seq}");
        let ret_ty = self
            .resolve_type_expr(ret)
            .map_err(|message| Diagnostic::error("E4008", message, ret.span))?;
        let mut child = Lowerer {
            table: self.table,
            decls: self.decls,
            self_type: self.self_type.clone(),
            current: 0,
            next_reg: 0,
            next_slot: 0,
            scopes: vec![HashMap::new()],
            scope_frames: Vec::new(),
            loops: Vec::new(),
            control_depths: Vec::new(),
            function: MirFunction {
                symbol: symbol.clone(),
                params: Vec::new(),
                ret: ret_ty.clone(),
                blocks: vec![MirBlock {
                    label: 0,
                    instrs: Vec::new(),
                    terminator: Terminator::Unreachable,
                }],
                locals: Vec::new(),
                span: expr.span,
                export: false,
            },
            unsafe_depth: 0,
            extern_symbols: self.extern_symbols,
            lambda_seq: self.lambda_seq,
            pending: Vec::new(),
            generic_subst: self.generic_subst.clone(),
            param_shells: Vec::new(),
            mono: self.mono,
            suppress_nested_escape: false,
            capture_payload_enum: false,
            string_prescan_escaped: HashSet::new(),
            return_escape_depth: 0,
            return_skip_slots: Vec::new(),
            captured_payload_enum: None,
        };
        // Lambda array value parameters are cloned and owned like ordinary
        // function parameters (v0.5 M23C 44th/68th slices).
        let param_types = child.install_params(params, self.self_type.as_deref(), true)?;
        child.emit(MirInstr::SourceLoc { span: expr.span });
        child.lower_block(body, true)?;
        if !child.is_terminated() && child.function.ret == MirTy::Unit {
            child.release_param_shells(None);
            child.terminate(Terminator::Return(None));
        }
        let nested = std::mem::take(&mut child.pending);
        self.pending.push(child.function);
        self.pending.extend(nested);
        let dst = self.temp();
        self.emit(MirInstr::GlobalAddr {
            dst,
            ty: MirTy::FnPtr(param_types, Box::new(ret_ty)),
            symbol,
        });
        Ok(dst)
    }

    // -- types -------------------------------------------------------------

    /// Build the declaration-order `T -> concrete MirTy` map for a generic
    /// struct instance from the checker's AST type (v0.5 M23C 34th slice).
    fn struct_subst_for(&self, ast_ty: Option<Ty>) -> HashMap<String, MirTy> {
        let Some(Ty::Struct(name, args)) = ast_ty else {
            return HashMap::new();
        };
        let Some(definition) = self.decls.struct_def(&name) else {
            return HashMap::new();
        };
        let mut subst = HashMap::new();
        for (generic, arg) in definition.generics.iter().zip(args.iter()) {
            if let Some(concrete) = self.mir_ty_from_ty(arg) {
                subst.insert(generic.clone(), concrete);
            }
        }
        subst
    }

    /// Rigid substitutions for a field access/literal: the enclosing
    /// function's generic substitution plus the struct's declaration-order
    /// arguments (the latter win) (v0.5 M23C 34th slice).
    fn field_subst(&self, ast_ty: Option<Ty>) -> HashMap<String, MirTy> {
        let mut subst = self.generic_subst.clone();
        subst.extend(self.struct_subst_for(ast_ty));
        subst
    }

    /// Like [`Self::field_subst`] but derives the struct arguments from a
    /// canonical MIR struct name (`Box<i64>`) instead of the AST type.
    fn field_subst_name(&self, canonical: &str) -> HashMap<String, MirTy> {
        let mut subst = self.generic_subst.clone();
        if let Some(definition) = self.decls.struct_def(canonical) {
            if let Some(args) = canonical_type_args(canonical) {
                for (generic, arg) in definition.generics.iter().zip(args) {
                    subst.insert(generic.clone(), arg);
                }
            }
        }
        subst
    }

    fn resolve_type_expr(&self, ty: &TypeExpr) -> Result<MirTy, String> {
        self.resolve_type_expr_subst(ty, &self.generic_subst)
    }

    /// Resolve a type expression with an explicit rigid-parameter substitution
    /// table. Used for generic struct fields where the declaration's `T` must
    /// be replaced by the instantiated argument (v0.5 M23C 34th slice).
    fn resolve_type_expr_subst(
        &self,
        ty: &TypeExpr,
        subst: &HashMap<String, MirTy>,
    ) -> Result<MirTy, String> {
        match &ty.kind {
            TypeExprKind::Unit => Ok(MirTy::Unit),
            TypeExprKind::Array { elem, .. } => Ok(MirTy::ptr(MirTy::Array(Box::new(
                self.resolve_type_expr_subst(elem, subst)?,
            )))),
            TypeExprKind::Ref { ty, .. } => Ok(MirTy::ptr(self.resolve_type_expr_subst(ty, subst)?)),
            TypeExprKind::Fn { params, ret } => {
                let params = params
                    .iter()
                    .map(|param| self.resolve_type_expr_subst(param, subst))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(MirTy::FnPtr(
                    params,
                    Box::new(self.resolve_type_expr_subst(ret, subst)?),
                ))
            }
            TypeExprKind::Option(inner) => Ok(MirTy::ptr(MirTy::Enum(format!(
                "Option<{}>",
                self.resolve_type_expr_subst(inner, subst)?
            )))),
            TypeExprKind::Error => Ok(MirTy::Unit),
            TypeExprKind::Path { path, args } => {
                let Some(last) = path.segments.last() else {
                    return Err("empty type path".to_string());
                };
                let name = last.name.as_str();
                // A rigid generic parameter is replaced by its monomorphised
                // concrete type (M23C 27th slice).
                if path.segments.len() == 1 && args.is_empty() {
                    if let Some(concrete) = subst.get(name) {
                        return Ok(concrete.clone());
                    }
                    // v0.4 type aliases (module-qualified) expand to their
                    // target type (M24 cross-module constant support).
                    if let Some(alias) = self.decls.aliases.get(name) {
                        return self.resolve_type_expr_subst(alias, subst);
                    }
                }
                let arg_tys = args
                    .iter()
                    .map(|arg| self.resolve_type_expr_subst(arg, subst))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(match name {
                    "Unit" | "Void" => MirTy::Unit,
                    "Bool" => MirTy::Bool,
                    "Char" => MirTy::Char,
                    "String" => MirTy::String,
                    "Int" => MirTy::I64,
                    "Float" => MirTy::F64,
                    other if IntTy::from_name(other).is_some() => {
                        int_ty(IntTy::from_name(other).unwrap())
                    }
                    "Float32" => MirTy::F32,
                    "Float64" => MirTy::F64,
                    "Option" => MirTy::ptr(MirTy::Enum(format!(
                        "Option<{}>",
                        arg_tys
                            .first()
                            .map(ToString::to_string)
                            .unwrap_or_else(|| "unit".to_string())
                    ))),
                    "Result" => MirTy::ptr(MirTy::Enum(format!(
                        "Result<{},{}>",
                        arg_tys
                            .first()
                            .map(ToString::to_string)
                            .unwrap_or_else(|| "unit".to_string()),
                        arg_tys
                            .get(1)
                            .map(ToString::to_string)
                            .unwrap_or_else(|| "unit".to_string())
                    ))),
                    "Self" => match &self.self_type {
                        Some(name) => {
                            // `Self` in an enum impl resolves to the enum
                            // type so method receiver slots match
                            // (v0.5 M23C 111th/112th slices).
                            let base = base_type_name(name);
                            let base = base.rsplit("::").next().unwrap_or(base);
                            if self.decls.enums.contains_key(base) {
                                MirTy::ptr(MirTy::Enum(name.clone()))
                            } else {
                                MirTy::ptr(MirTy::Struct(name.clone()))
                            }
                        }
                        None => return Err("`Self` is only valid inside an impl block".to_string()),
                    },
                    other => {
                        let canonical = canonical_type_name(other, &arg_tys);
                        if self.decls.enums.contains_key(other) {
                            MirTy::ptr(MirTy::Enum(canonical))
                        } else {
                            // Types validated by the checker but not declared in
                            // this source (prelude/runtime types such as
                            // `Error`) are represented as opaque heap values.
                            MirTy::ptr(MirTy::Struct(canonical))
                        }
                    }
                })
            }
        }
    }

    fn mir_ty_from_ty(&self, ty: &Ty) -> Option<MirTy> {
        Some(match ty {
            Ty::Unit => MirTy::Unit,
            Ty::Bool => MirTy::Bool,
            Ty::Char => MirTy::Char,
            Ty::String => MirTy::String,
            Ty::Int(int) => int_ty(*int),
            Ty::Float(FloatTy::F32) => MirTy::F32,
            Ty::Float(FloatTy::F64) => MirTy::F64,
            Ty::Array(inner) => MirTy::ptr(MirTy::Array(Box::new(self.mir_ty_from_ty(inner)?))),
            Ty::ArrayN(inner, len) => {
                MirTy::ptr(MirTy::ArrayN(Box::new(self.mir_ty_from_ty(inner)?), *len))
            }
            Ty::Option(inner) => MirTy::ptr(MirTy::Enum(format!(
                "Option<{}>",
                self.mir_ty_from_ty(inner)?
            ))),
            Ty::Result(ok, err) => MirTy::ptr(MirTy::Enum(format!(
                "Result<{},{}>",
                self.mir_ty_from_ty(ok)?,
                self.mir_ty_from_ty(err)?
            ))),
            Ty::Ref { inner, .. } => MirTy::ptr(self.mir_ty_from_ty(inner)?),
            Ty::Fn(params, ret) => MirTy::FnPtr(
                params
                    .iter()
                    .map(|param| self.mir_ty_from_ty(param))
                    .collect::<Option<Vec<_>>>()?,
                Box::new(self.mir_ty_from_ty(ret)?),
            ),
            Ty::Struct(name, args) => MirTy::ptr(MirTy::Struct(canonical_type_name(
                base_type_name(name),
                &args
                    .iter()
                    .map(|arg| self.mir_ty_from_ty(arg))
                    .collect::<Option<Vec<_>>>()?,
            ))),
            Ty::Enum(name, args) => MirTy::ptr(MirTy::Enum(canonical_type_name(
                base_type_name(name),
                &args
                    .iter()
                    .map(|arg| self.mir_ty_from_ty(arg))
                    .collect::<Option<Vec<_>>>()?,
            ))),
            // Inside a monomorphised function the checker still reports the
            // rigid parameter; substitute the inferred concrete type
            // (M23C 27th slice).
            Ty::Generic(name) => self.generic_subst.get(name)?.clone(),
            Ty::Var(_) | Ty::Error => return None,
        })
    }

    /// Payload types for a variant pattern. User enums come from their
    /// declaration; `Option`/`Result` payloads come from the checker's resolved
    /// type for the scrutinee.
    fn variant_payload_types(
        &self,
        enum_name: &str,
        variant: &str,
        scrutinee_ast_ty: Option<&Ty>,
    ) -> Option<Vec<MirTy>> {
        let base = base_type_name(enum_name);
        if let Some(definition) = self.decls.enums.get(base) {
            let (_, payload) = definition
                .variants
                .iter()
                .find(|(name, _)| name == variant)?;
            // Substitute the enum's generic arguments from the scrutinee's
            // canonical MIR name so payload bindings on generic enums get
            // their instantiated types (`Opt<Inner>` `Full(T)` -> `Inner`)
            // (v0.5 M23C 113th slice).
            let mut subst = self.generic_subst.clone();
            if let Some(args) = canonical_type_args(enum_name) {
                for (generic, arg) in definition.generics.iter().zip(args) {
                    subst.insert(generic.clone(), arg);
                }
            }
            return payload
                .iter()
                .map(|ty| self.resolve_type_expr_subst(ty, &subst))
                .collect::<Result<Vec<_>, _>>()
                .ok();
        }
        match (base, variant) {
            ("Option", "Some" | "some") => match scrutinee_ast_ty {
                Some(Ty::Option(inner)) => Some(vec![self.mir_ty_from_ty(inner)?]),
                _ => None,
            },
            ("Option", "None" | "none") => Some(Vec::new()),
            ("Result", "Ok" | "ok") => match scrutinee_ast_ty {
                Some(Ty::Result(ok, _)) => Some(vec![self.mir_ty_from_ty(ok)?]),
                _ => None,
            },
            ("Result", "Err" | "err") => match scrutinee_ast_ty {
                Some(Ty::Result(_, err)) => Some(vec![self.mir_ty_from_ty(err)?]),
                _ => None,
            },
            _ => None,
        }
    }

    fn expr_ty(&self, expr: &Expr, hint: Option<&MirTy>) -> Option<MirTy> {
        self.table
            .get(expr)
            .and_then(|ty| self.mir_ty_from_ty(&ty))
            .or_else(|| hint.cloned())
    }

    /// Type of the value actually produced by `lower_expr` for a place.
    ///
    /// The checker reports `self` (and `&var` receivers) as the dereferenced
    /// struct type, while lowering loads the stack slot's real type
    /// (`ptr<ptr<Struct>>`). Field/index lowering must use the real type so it
    /// inserts exactly one load (M23A bootstrap sources).
    fn actual_ty(&self, expr: &Expr) -> Option<MirTy> {
        match &expr.kind {
            ExprKind::SelfExpr => self.lookup_var("self").map(|info| info.ty.clone()),
            ExprKind::Path(path) => path
                .last()
                .and_then(|name| self.lookup_var(&name.name))
                .map(|info| info.ty.clone()),
            _ => self.expr_ty(expr, None),
        }
    }

    /// Lower `expr?` (v0.5 M22H).
    ///
    /// The value is an `Option<T>`/`Result<T, E>` pointer; tag 0 is
    /// `Some`/`Ok` and tag 1 is `None`/`Err`. On the error path the original
    /// value is returned from the current function (a bitcast keeps the
    /// `{tag, payload}` layout intact); otherwise the payload is extracted and
    /// evaluation continues in the fallthrough block.
    fn lower_try(&mut self, expr: &Expr, inner: &Expr) -> Result<VReg, Diagnostic> {
        let place = field_path_name(inner).is_some();
        let saved_suppress = self.suppress_nested_escape;
        if place {
            self.suppress_nested_escape = true;
        }
        let lowered = self.lower_expr(inner, None);
        self.suppress_nested_escape = saved_suppress;
        let value = lowered?;
        // Capture the outer temporary `Option`/`Result` enum block when this
        // `?` is the discarded top-level expression statement payload
        // extraction (v0.5 M23C 74th slice). The ok path releases it after the
        // payload cleanups; the err path returns the enum value to the caller.
        if self.capture_payload_enum
            && self.is_option_result_expr(inner)
            && self.fresh_object_expr(inner)
        {
            self.captured_payload_enum = Some(value);
        }
        let value_ty = self.expr_ty(inner, None).ok_or_else(|| {
            Diagnostic::error(
                "E4008",
                "cannot determine the type of the `?` operand in MIR lowering",
                expr.span,
            )
        })?;
        let ast_ty = self.table.get(inner);
        let payload_ty = match ast_ty {
            Some(Ty::Result(ok, _)) => self.mir_ty_from_ty(&ok).ok_or_else(|| {
                Diagnostic::error(
                    "E4008",
                    "`?` result payload is not representable in MIR",
                    expr.span,
                )
            })?,
            Some(Ty::Option(ok)) => self.mir_ty_from_ty(&ok).ok_or_else(|| {
                Diagnostic::error(
                    "E4008",
                    "`?` option payload is not representable in MIR",
                    expr.span,
                )
            })?,
            _ => {
                return Err(Diagnostic::error(
                    "E4008",
                    "`?` lowering expects an `Option`/`Result` operand",
                    expr.span,
                ))
            }
        };
        let return_ty = self.function.ret.clone();
        if !matches!(return_ty, MirTy::Ptr(_)) {
            return Err(Diagnostic::error(
                "E4008",
                format!(
                    "`?` propagation requires the enclosing function to return `Option`/`Result`, found `{return_ty}`"
                ),
                expr.span,
            ));
        }
        // The ok path hands out an alias to the extracted payload; drop only
        // that payload slot from the operand's nested ledger so the enum root
        // and any error payload still release (v0.5 M23C 58th slice).
        if !self.mark_nested_payload_escape(inner, 0, 0) {
            self.mark_nested_escape(inner);
        }
        let tag = self.temp();
        self.emit(MirInstr::EnumTag {
            dst: tag,
            ty: MirTy::I64,
            value,
        });
        let one = self.temp();
        self.emit(MirInstr::Const {
            dst: one,
            ty: MirTy::I64,
            value: Const::Int(1),
        });
        let is_err = self.temp();
        self.emit(MirInstr::Compare {
            dst: is_err,
            ty: MirTy::I64,
            pred: CmpPred::Eq,
            lhs: tag,
            rhs: one,
        });
        let err_block = self.new_block();
        let ok_block = self.new_block();
        self.terminate(Terminator::CondBr {
            cond: is_err,
            then_block: err_block,
            else_block: ok_block,
        });
        self.switch_to(err_block);
        let returned = if value_ty == return_ty {
            value
        } else {
            let returned = self.temp();
            self.emit(MirInstr::Cast {
                dst: returned,
                from: value_ty,
                to: return_ty,
                kind: CastKind::Bitcast,
                value,
            });
            returned
        };
        // `?` leaves the function early; owned parameter shells are still
        // released here (v0.5 M23C 44th slice).
        self.release_param_shells(None);
        self.terminate(Terminator::Return(Some(returned)));
        self.switch_to(ok_block);
        let payload = self.temp();
        self.emit(MirInstr::EnumPayload {
            dst: payload,
            ty: payload_ty,
            value,
            index: 0,
        });
        // Release the outer temporary `Option`/`Result` enum block of a fresh
        // constructor operand on the ok path outside a capture context (v0.5
        // M23C 81st slice). The error path transfers the enum value to the
        // caller and must not release it.
        if !self.capture_payload_enum
            && self.is_option_result_expr(inner)
            && self.fresh_object_expr(inner)
        {
            self.call_void("tess_free", vec![value]);
        }
        Ok(payload)
    }

    /// True when `expr` has a static or actual `Option`/`Result` type
    /// (v0.5 M23C 69th slice). Mirrors the reference receiver check used by
    /// payload extraction ownership.
    fn is_option_result_expr(&self, expr: &Expr) -> bool {
        self.expr_ty(expr, None)
            .as_ref()
            .and_then(option_result_enum_base)
            .is_some()
            || self
                .actual_ty(expr)
                .as_ref()
                .and_then(option_result_enum_base)
                .is_some()
    }

    /// True when `expr` yields a caller-owned array shell from an
    /// `Option`/`Result` payload extraction without aliasing a binding
    /// (v0.5 M23C 69th slice). A zero-argument `unwrap`/`unwrap_err` on a
    /// non-`Option`/`Result` receiver is an ordinary user method (fresh
    /// shell); an `Option`/`Result` receiver (or `?` operand) transfers the
    /// payload shell only when it is itself a fresh temporary constructor
    /// expression with no binding alias.
    fn fresh_payload_extract_owned(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } if args.is_empty()
                && matches!(method.name.as_str(), "unwrap" | "unwrap_err") =>
            {
                if !self.is_option_result_expr(receiver) {
                    return true;
                }
                self.fresh_object_expr(receiver)
                    || self.fresh_array_get_option_expr(receiver)
            }
            ExprKind::Try(inner) => {
                self.is_option_result_expr(inner)
                    && self.fresh_object_expr(inner)
            }
            ExprKind::Paren(inner) => {
                self.fresh_payload_extract_owned(inner)
            }
            _ => false,
        }
    }

    /// True when `expr` is a built-in array `get` call on a fresh temporary
    /// array receiver whose `Option` payload shell is caller-owned (v0.5 M23C
    /// 88th slice). `get` clones a nested array payload's inner shell before
    /// releasing the receiver, so `unwrap`/`unwrap_err` transfers that shell
    /// to the enclosing binding without cloning it a second time. Borrowed
    /// receivers keep their payload alias and stay unowned.
    fn fresh_array_get_option_expr(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } if method.name == "get" && args.len() == 1 => {
                self.fresh_array_shell_expr(receiver)
            }
            ExprKind::Call { callee, args } if args.len() == 2 => {
                match &callee.kind {
                    ExprKind::Path(path) if path.segments.len() == 2 => {
                        path.segments[0].name == "vec"
                            && path.segments[1].name == "get"
                            && self.fresh_array_shell_expr(&args[0])
                    }
                    _ => false,
                }
            }
            ExprKind::Paren(inner) => {
                self.fresh_array_get_option_expr(inner)
            }
            _ => false,
        }
    }

    /// True when `expr` is a `?` extracting an array payload from a fresh
    /// temporary `Option`/`Result` constructor (v0.5 M23C 69th slice).
    fn owned_try_array_expr(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Try(inner) => {
                self.is_option_result_expr(inner)
                    && self.fresh_object_expr(inner)
            }
            ExprKind::Paren(inner) => self.owned_try_array_expr(inner),
            _ => false,
        }
    }

    /// True when `expr` extracts an array payload from an `Option`/`Result`
    /// (`unwrap`/`unwrap_err` or `?`) whether or not the operand is a fresh
    /// temporary (v0.5 M23C 70th slice). Temporary operands hand over the
    /// original payload shell (69th slice); other operands are cloned by
    /// `clone_array_value`, and the binding owns that cloned shell as well.
    fn payload_extract_array_expr(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } if args.is_empty()
                && matches!(method.name.as_str(), "unwrap" | "unwrap_err") =>
            {
                self.is_option_result_expr(receiver)
            }
            ExprKind::Try(inner) => self.is_option_result_expr(inner),
            ExprKind::Paren(inner) => {
                self.payload_extract_array_expr(inner)
            }
            _ => false,
        }
    }

    /// Fresh object payload constructor of a temporary `Option`/`Result`
    /// payload extraction (v0.5 M23C 73rd slice). Returns the constructor
    /// argument when `expr` is zero-argument `unwrap`/`unwrap_err` on an
    /// `Option`/`Result` receiver or `?` on an `Option`/`Result` operand, the
    /// operand is a fresh temporary constructor, and its single argument is a
    /// fresh object constructor. The outer temporary enum block stays
    /// leak-safe; only the discarded payload object block is owned here.
    fn fresh_payload_object_expr<'b>(&self, expr: &'b Expr) -> Option<&'b Expr> {
        let operand = match &expr.kind {
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } if args.is_empty()
                && matches!(method.name.as_str(), "unwrap" | "unwrap_err")
                && self.is_option_result_expr(receiver) =>
            {
                receiver.as_ref()
            }
            ExprKind::Try(inner) if self.is_option_result_expr(inner) => {
                inner.as_ref()
            }
            ExprKind::Paren(inner) => {
                return self.fresh_payload_object_expr(inner)
            }
            _ => return None,
        };
        self.fresh_constructor_object_payload(operand)
    }

    /// True when `expr` extracts an object payload from a fresh temporary
    /// `Option`/`Result` constructor and the payload itself is a fresh object
    /// value (v0.5 M23C 94th slice). The extracted payload type must match the
    /// constructor argument type so heterogeneous `Result` payloads are never
    /// misclassified. The outer temporary enum block is released separately;
    /// the payload object block transfers to the caller.
    fn fresh_payload_object_owned(&self, expr: &Expr) -> bool {
        let Some(payload) = self.fresh_payload_object_expr(expr) else {
            return false;
        };
        let (Some(ty), Some(payload_ty)) = (
            self.expr_ty(expr, None),
            self.expr_ty(payload, None),
        ) else {
            return false;
        };
        ty == payload_ty && self.is_object_value(&ty)
    }

    /// Single argument of a fresh temporary constructor call (`some`/`ok`/
    /// `err` or a known enum variant), including parenthesized forms
    /// (v0.5 M23C 75th slice). Shared by the object and Map payload helpers.
    fn fresh_constructor_payload<'b>(
        &self,
        expr: &'b Expr,
    ) -> Option<&'b Expr> {
        match &expr.kind {
            ExprKind::Paren(inner) => {
                self.fresh_constructor_payload(inner)
            }
            ExprKind::Call { callee, args } => {
                let ExprKind::Path(path) = &callee.kind else {
                    return None;
                };
                let is_constructor = if path.segments.len() == 1 {
                    matches!(
                        path.segments[0].name.as_str(),
                        "some" | "ok" | "err"
                    )
                } else {
                    let enum_name =
                        path.segments[path.segments.len() - 2].name.clone();
                    path.segments
                        .last()
                        .map(|ident| {
                            self.decls.enum_tag(&enum_name, &ident.name).is_some()
                        })
                        .unwrap_or(false)
                };
                if !is_constructor || !self.fresh_object_expr(expr) {
                    return None;
                }
                if args.len() != 1 {
                    return None;
                }
                Some(&args[0])
            }
            _ => None,
        }
    }

    /// Extract the fresh object argument of a temporary constructor call
    /// (`some`/`ok`/`err` or a known enum variant) used as the source of a
    /// payload extraction (v0.5 M23C 73rd slice).
    fn fresh_constructor_object_payload<'b>(
        &self,
        expr: &'b Expr,
    ) -> Option<&'b Expr> {
        let arg = self.fresh_constructor_payload(expr)?;
        if !self.fresh_object_expr(arg) {
            return None;
        }
        let ty = self.expr_ty(arg, None)?;
        if !self.is_object_value(&ty) {
            return None;
        }
        Some(arg)
    }

    /// Fresh Map payload of a temporary `Option`/`Result` payload extraction
    /// (v0.5 M23C 75th slice). Returns the constructor argument when `expr` is
    /// zero-argument `unwrap`/`unwrap_err` on an `Option`/`Result` receiver or
    /// `?` on an `Option`/`Result` operand whose operand is a fresh temporary
    /// constructor with a single Map argument. The constructor holds one Map
    /// reference (owned transfer or retain); releasing the extracted payload
    /// balances that reference.
    fn fresh_payload_map_expr<'b>(&self, expr: &'b Expr) -> Option<&'b Expr> {
        let operand = match &expr.kind {
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } if args.is_empty()
                && matches!(method.name.as_str(), "unwrap" | "unwrap_err")
                && self.is_option_result_expr(receiver) =>
            {
                receiver.as_ref()
            }
            ExprKind::Try(inner) if self.is_option_result_expr(inner) => {
                inner.as_ref()
            }
            ExprKind::Paren(inner) => {
                return self.fresh_payload_map_expr(inner)
            }
            _ => return None,
        };
        self.fresh_constructor_payload(operand)
    }

    /// Outer temporary `Option`/`Result` constructor of a discarded payload
    /// extraction in an expression statement (v0.5 M23C 74th slice). Matches
    /// zero-argument `unwrap`/`unwrap_err` on an `Option`/`Result` fresh
    /// constructor receiver or `?` on a fresh constructor operand, including
    /// parenthesized forms. The returned operand is the expression whose enum
    /// block is allocated by `EnumNew`.
    fn fresh_payload_enum_expr<'b>(&self, expr: &'b Expr) -> Option<&'b Expr> {
        match &expr.kind {
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } if args.is_empty()
                && matches!(method.name.as_str(), "unwrap" | "unwrap_err")
                && self.is_option_result_expr(receiver)
                && self.fresh_object_expr(receiver) =>
            {
                Some(receiver.as_ref())
            }
            ExprKind::Try(inner)
                if self.is_option_result_expr(inner)
                    && self.fresh_object_expr(inner) =>
            {
                Some(inner.as_ref())
            }
            ExprKind::Paren(inner) => self.fresh_payload_enum_expr(inner),
            _ => None,
        }
    }

    /// True when `expr` extracts an array payload from an `Option`/`Result`
    /// receiver via `unwrap`/`unwrap_err` (v0.5 M23C 66th slice). Returning
    /// the extracted array aliases the enum's payload shell, which the source
    /// binding releases on return, so the return value must be copied first
    /// unless the receiver is a fresh temporary (69th slice).
    fn array_payload_extract_expr(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } if args.is_empty()
                && matches!(method.name.as_str(), "unwrap" | "unwrap_err") =>
            {
                self.is_option_result_expr(receiver)
            }
            ExprKind::Paren(inner) => self.array_payload_extract_expr(inner),
            _ => false,
        }
    }

    // -- statements --------------------------------------------------------

    fn lower_block(&mut self, block: &Block, new_scope: bool) -> Result<(), Diagnostic> {
        if new_scope && self.scope_frames.is_empty() {
            self.string_prescan_escaped = collect_string_escape_names(block);
        }
        if new_scope {
            self.push_scope();
        }
        for stmt in &block.stmts {
            if self.is_terminated() {
                break;
            }
            self.emit(MirInstr::SourceLoc {
                span: stmt_span(stmt),
            });
            self.lower_stmt(stmt)?;
        }
        if new_scope {
            self.pop_scope();
        }
        Ok(())
    }

    fn lower_stmt(&mut self, stmt: &Stmt) -> Result<(), Diagnostic> {
        match stmt {
            Stmt::Let(item) => {
                let hint = item
                    .ty
                    .as_ref()
                    .map(|ty| self.resolve_type_expr(ty))
                    .transpose()
                    .map_err(|message| Diagnostic::error("E4008", message, item.span))?;
                let value = self.lower_expr(&item.value, hint.as_ref())?;
                let ty = hint
                    .or_else(|| self.expr_ty(&item.value, None))
                    .ok_or_else(|| {
                        Diagnostic::error(
                            "E4008",
                            format!(
                                "cannot determine the MIR type of `{}` (M18 initial cut)",
                                item.name.name
                            ),
                            item.span,
                        )
                    })?;
                let slot = self.alloc_user_slot(ty.clone(), item.name.name.clone());
                let owned_map = self.is_map_value(&ty);
                // Aggregate bindings track direct maps carried by a struct,
                // enum/Option/Result or `[Map]` (v0.5 M23C thirty-eighth slice).
                let mut value = value;
                let mut agg = AggKind::None;
                let composite = self.aggregate_carries_map(&ty);
                // A fresh constructor block is owned by this binding (v0.5
                // M23C 41st slice); a borrowed alias never frees its source.
                let owned_obj = self.fresh_object_expr(&item.value)
                    && self.is_object_value(&ty);
                // A local array value owns its own 16-byte shell: the
                // non-aggregate path clones borrowed values or takes over a
                // fresh literal/direct call result, and `setup_agg_binding`
                // clones borrowed aggregate arrays (v0.5 M23C 43rd/67th
                // slices). Indirect calls and payload extraction keep the
                // conservative unowned path.
                let owned_shell =
                    self.shell_owned_expr(&item.value, &ty, composite);
                // A fresh `String` initializer (literal, concatenation,
                // allocating `format`, copy-producing method) is owned by the
                // binding; an aliased initializer marks its owned sources
                // leak-safe (v0.6.16).
                let owned_str =
                    matches!(ty, MirTy::String) && self.fresh_string_expr(&item.value);
                if matches!(ty, MirTy::String) && !owned_str {
                    self.mark_string_escape_aliases(&item.value);
                }
                // Fresh nested object initializers transfer their direct array
                // fields/payloads to this binding (v0.5 M23C 49th slice).
                let nested = if owned_obj {
                    self.owned_nested_slots(&item.value, &ty)
                } else {
                    OwnedNested::default()
                };
                if self.is_object_value(&ty) && !owned_obj
                    && direct_path_name(&item.value).is_some()
                {
                    self.mark_struct_escape(&item.value);
                }
                let tracked = composite || owned_obj;
                if tracked {
                    let owned = self.value_expr_owned(&item.value, &ty);
                    if !owned && self.is_agg_array(&ty) {
                        // The copy shares the source buffer; the source must
                        // never walk its elements afterwards (M23C 40th slice).
                        self.mark_agg_array_escape(&item.value);
                    }
                    let (stored, kind) = self.setup_agg_binding(&ty, value, owned, item.span);
                    value = stored;
                    agg = kind;
                } else if !self.fresh_array_shell_expr(&item.value) {
                    // `let b = a` copies the array value: a fresh shell shares
                    // the buffer, and the first write copies it (M24 third
                    // slice). A freshly constructed literal or a direct call
                    // result already produces the binding's own shell, so
                    // cloning it would leak the original (v0.5 M23C 43rd/67th
                    // slices).
                    value = self.clone_array_value(value, &ty);
                }
                self.scopes.last_mut().expect("scope").insert(
                    item.name.name.clone(),
                    VarInfo {
                        slot,
                        ty: ty.clone(),
                        owned_map,
                        agg: agg.clone(),
                        escaped: false,
                        owned_obj,
                        owned_shell,
                        nested_owned: !nested.slots.is_empty(),
                        owned_str,
                    },
                );
                if owned_str {
                    if let Some(frame) = self.scope_frames.last_mut() {
                        frame.strings.push(StrBinding {
                            slot,
                            escaped: false,
                        });
                    }
                }
                // Copying a borrowed `Map` adds one owner; a call result is
                // transferred as is (v0.5 M23C thirty-seventh slice).
                if owned_map {
                    if !self.map_expr_owned(&item.value) {
                        self.emit_map_retain(value);
                    }
                    if let Some(frame) = self.scope_frames.last_mut() {
                        frame.maps.push((slot, ty.clone()));
                    }
                }
                if !matches!(agg, AggKind::None) || owned_obj || owned_shell {
                    self.record_agg_binding(
                        slot,
                        ty.clone(),
                        &agg,
                        owned_obj,
                        owned_shell,
                        matches!(agg, AggKind::Array),
                        nested.slots.clone(),
                    );
                }
                let addr = self.emit_stack_addr(slot, ty.clone(), item.span);
                self.emit(MirInstr::Store {
                    ty,
                    ptr: addr,
                    value,
                });
                Ok(())
            }
            Stmt::Expr(item) => {
                let capture_enum = self.fresh_payload_enum_expr(&item.expr).is_some();
                if capture_enum {
                    self.capture_payload_enum = true;
                    self.captured_payload_enum = None;
                }
                let lowered = self.lower_expr(&item.expr, None);
                if capture_enum {
                    self.capture_payload_enum = false;
                }
                let captured_enum = if capture_enum {
                    self.captured_payload_enum.take()
                } else {
                    None
                };
                let value = lowered?;
                // A discarded owned `Map` temporary (including a fresh
                // temporary `Option`/`Result` constructor payload extraction,
                // v0.5 M23C 75th/76th slices) is released immediately.
                if self.expr_is_map(&item.expr) && self.map_expr_owned(&item.expr) {
                    self.emit_map_release_value(value);
                }
                // A discarded owned array temporary (literal, call/method
                // result, or fresh `Option`/`Result` payload extraction)
                // releases its 16-byte shell and buffer reference immediately
                // (v0.5 M23C 71st slice). Borrowed path/field/index reads and
                // non-fresh payload extractions stay unowned.
                if self.fresh_array_shell_expr(&item.expr) {
                    if let Some(ty) = self.expr_ty(&item.expr, None) {
                        if self.is_array_value(&ty) {
                            self.release_array_temp(value, &ty);
                        }
                    }
                }
                // A discarded fresh struct/enum constructor temporary releases
                // its carried Map snapshots, fresh nested object tree, direct
                // array shells and the object block itself (v0.5 M23C 72nd
                // slice). Call results and projections stay leak-safe.
                if self.fresh_object_expr(&item.expr)
                    && !self.fresh_payload_object_owned(&item.expr)
                {
                    if let Some(ty) = self.expr_ty(&item.expr, None) {
                        if self.is_object_value(&ty) {
                            self.release_fresh_object_temp(
                                value,
                                &ty,
                                &item.expr,
                                item.span,
                            );
                        }
                    }
                }
                // A discarded fresh object payload extracted from a temporary
                // `Option`/`Result` constructor releases its carried Map
                // snapshots, fresh nested object tree, direct array shells and
                // the payload block itself (v0.5 M23C 73rd slice). The outer
                // temporary enum block stays leak-safe.
                if let Some(payload) = self.fresh_payload_object_expr(&item.expr)
                {
                    if let (Some(ty), Some(payload_ty)) = (
                        self.expr_ty(&item.expr, None),
                        self.expr_ty(payload, None),
                    ) {
                        if ty == payload_ty && self.is_object_value(&ty) {
                            self.release_fresh_object_temp(
                                value,
                                &ty,
                                payload,
                                item.span,
                            );
                        }
                    }
                }
                // A discarded Map payload extracted from a fresh temporary
                // `Option`/`Result` constructor was already released by the
                // unified owned-map cleanup above (v0.5 M23C 75th/76th slices).
                // A discarded payload extraction from a fresh temporary
                // `Option`/`Result` constructor frees the outer enum block
                // itself after the payload cleanups above (v0.5 M23C 74th
                // slice). The payload block/shell/maps are owned by their own
                // binding or released by the preceding paths; freeing the
                // outer block never dereferences the payload pointer.
                // A discarded freshly allocated `String` temporary releases
                // its reference immediately (v0.6.16).
                if matches!(self.expr_ty(&item.expr, None), Some(MirTy::String))
                    && self.allocates_string(&item.expr)
                {
                    self.emit_string_release_value(value);
                }
                if let Some(enum_reg) = captured_enum {
                    self.call_void("tess_free", vec![enum_reg]);
                }
                Ok(())
            }
            Stmt::Assign(item) => self.lower_assign(item),
            Stmt::If(item) => self.lower_if(item),
            Stmt::While(item) => self.lower_while(item),
            Stmt::For(item) => self.lower_for(item),
            Stmt::Match(item) => self.lower_match(item),
            Stmt::Return(item) => {
                match &item.value {
                    Some(expr) => {
                        let hint = self.function.ret.clone();
                        // Return expressions hand values to the caller and
                        // terminate: alias marking inside them skips release
                        // for this exit only instead of tainting the variable
                        // for later reassignments (v0.6.18).
                        self.return_escape_depth += 1;
                        self.return_skip_slots.clear();
                        let lowered = self.lower_expr(expr, Some(&hint));
                        let mut value = match lowered {
                            Ok(value) => value,
                            Err(diagnostic) => {
                                self.return_escape_depth -= 1;
                                self.return_skip_slots.clear();
                                return Err(diagnostic);
                            }
                        };
                        let mut skip_slot = None;
                        // Returning a direct object local transfers its heap
                        // block to the caller; a field/index projection yields
                        // a nested object that is never freed here (v0.5 M23C
                        // 41st slice).
                        if self.is_object_value(&hint) {
                            if let ExprKind::Path(path) = &expr.kind {
                                if path.segments.len() == 1 {
                                    if let Some(info) = self
                                        .lookup_var(&path.segments[0].name)
                                    {
                                        skip_slot = Some(info.slot);
                                    }
                                }
                            }
                        }
                        // Returning a direct array local transfers the
                        // binding's shell reference to the caller (v0.5 M23C
                        // 43rd slice); a field/index projection borrows the
                        // container's shell and an Option/Result payload
                        // extraction aliases the enum's payload shell, so copy
                        // the array value before the source binding releases
                        // it (v0.5 M23C 65th/66th slices).
                        if self.is_array_value(&hint) {
                            let mut transferred = false;
                            if let ExprKind::Path(path) = &expr.kind {
                                if path.segments.len() == 1 {
                                    if let Some(info) = self
                                        .lookup_var(&path.segments[0].name)
                                    {
                                        if info.owned_shell {
                                            skip_slot = Some(info.slot);
                                            transferred = true;
                                        }
                                    }
                                }
                            }
                            if !transferred
                                && !self.aggregate_carries_map(&hint)
                                && (array_projection_expr(expr)
                                    || self.array_payload_extract_expr(expr))
                                && !self.fresh_payload_extract_owned(expr)
                            {
                                value = self.clone_array_value(value, &hint);
                            }
                        }
                        if self.is_map_value(&hint) {
                            // Returning a borrowed map value adds one owner;
                            // an owned local transfers its reference.
                            if !self.map_expr_owned(expr) {
                                let local_slot = match &expr.kind {
                                    ExprKind::Path(path) => path
                                        .last()
                                        .and_then(|ident| self.lookup_var(&ident.name))
                                        .filter(|info| info.owned_map)
                                        .map(|info| info.slot),
                                    _ => None,
                                };
                                match local_slot {
                                    Some(slot) => skip_slot = Some(slot),
                                    None => self.emit_map_retain(value),
                                }
                            }
                        } else if self.aggregate_carries_map(&hint) {
                            // An owned local transfers its aggregate reference;
                            // a borrowed value retains/clones the carried maps
                            // (v0.5 M23C 38th/39th slices).
                            if self.value_expr_owned(expr, &hint) {
                                if let ExprKind::Path(path) = &expr.kind {
                                    if path.segments.len() == 1 {
                                        if let Some(info) =
                                            self.lookup_var(&path.segments[0].name)
                                        {
                                            if !matches!(info.agg, AggKind::None) {
                                                skip_slot = Some(info.slot);
                                            }
                                        }
                                    }
                                }
                            } else {
                                value = self.borrow_carried_value(value, &hint);
                            }
                        }
                        // Returning an object-valued projection hands an alias
                        // to the caller; nested shells stay leaked (v0.5 M23C
                        // 49th slice).
                        if self.is_object_value(&hint) {
                            self.mark_nested_escape(expr);
                        }
                        // Returning an owned `String` local transfers it to the
                        // caller; an unowned alias keeps its owned sources
                        // leak-safe (v0.6.16).
                        if matches!(hint, MirTy::String) {
                            if let ExprKind::Path(path) = &expr.kind {
                                if path.segments.len() == 1 {
                                    if let Some(info) =
                                        self.lookup_var(&path.segments[0].name)
                                    {
                                        if info.owned_str
                                            && !info.escaped
                                            && !self.string_prescan_escaped
                                                .contains(&path.segments[0].name)
                                            && skip_slot.is_none()
                                        {
                                            skip_slot = Some(info.slot);
                                        }
                                    }
                                }
                            }
                            // `s.to_string()` on a `String` receiver is an
                            // identity alias; an owned local transfers through
                            // it like a direct path return (v0.6.18).
                            if skip_slot.is_none() {
                                if let ExprKind::MethodCall {
                                    receiver,
                                    method,
                                    args,
                                } = &expr.kind
                                {
                                    if method.name == "to_string"
                                        && args.is_empty()
                                        && self.expr_ty(receiver, None)
                                            == Some(MirTy::String)
                                    {
                                        if let Some(name) = direct_path_name(receiver) {
                                            if let Some(info) = self.lookup_var(&name) {
                                                if info.owned_str
                                                    && !info.escaped
                                                    && !self.string_prescan_escaped
                                                        .contains(&name)
                                                {
                                                    skip_slot = Some(info.slot);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if skip_slot.is_none()
                                && !self.allocates_string(expr)
                            {
                                self.mark_string_escape_aliases(expr);
                            }
                            // Every `String`-returning function hands the caller
                            // an owned reference (v0.6.18): a borrowed return
                            // adds one reference before the locals release.
                            if skip_slot.is_none() && !self.fresh_string_expr(expr) {
                                value = self.call_value(
                                    "tess_str_retain",
                                    vec![value],
                                    MirTy::String,
                                );
                            }
                        }
                        self.release_strings_for_return(skip_slot);
                        self.release_aggs_for_return(skip_slot);
                        self.release_maps_for_return(skip_slot);
                        self.release_param_shells(skip_slot);
                        self.terminate(Terminator::Return(Some(value)));
                        self.return_escape_depth -= 1;
                        self.return_skip_slots.clear();
                    }
                    None => {
                        self.return_skip_slots.clear();
                        self.release_strings_for_return(None);
                        self.release_aggs_for_return(None);
                        self.release_maps_for_return(None);
                        self.release_param_shells(None);
                        self.terminate(Terminator::Return(None));
                    }
                }
                Ok(())
            }
            Stmt::Break(span) => {
                let Some(context) = self.loops.last() else {
                    return Err(Diagnostic::error("E2001", "`break` outside a loop", *span));
                };
                let target = context.break_block;
                let depth = context.scope_depth;
                self.release_strings_above(depth);
                self.release_aggs_above(depth);
                self.release_maps_above(depth);
                self.terminate(Terminator::Goto(target));
                Ok(())
            }
            Stmt::Continue(span) => {
                let Some(context) = self.loops.last() else {
                    return Err(Diagnostic::error(
                        "E2001",
                        "`continue` outside a loop",
                        *span,
                    ));
                };
                let target = context.continue_block;
                let depth = context.scope_depth;
                self.release_strings_above(depth);
                self.release_aggs_above(depth);
                self.release_maps_above(depth);
                self.terminate(Terminator::Goto(target));
                Ok(())
            }
            Stmt::Block(block) => self.lower_block(block, true),
        }
    }

    fn lower_assign(&mut self, item: &crate::ast::AssignStmt) -> Result<(), Diagnostic> {
        // Array element assignment (`xs[i] = v` and compound `xs[i] += v`) is
        // lowered directly to `ArrayGet`/`ArraySet`: the element address is
        // not modelled as a place yet, and the MIR/runtime already handle
        // bounds checks in `array_set`. The operand order (array, index, value)
        // matches an index read so the bootstrap lowering can mirror it
        // instruction for instruction. Compound forms read the current value
        // after evaluating the right-hand side, matching the generic place
        // path (`lower_place` → rhs → load → binary → store).
        if let ExprKind::Index { target, index } = &item.target.kind {
            // Writing an element mutates the buffer; a tracked aggregate array
            // escapes so its element walk can never observe a copied buffer
            // (M23C 40th slice).
            self.mark_agg_array_escape(target);
            let array = self.lower_expr(target, None)?;
            let index = self.lower_expr(index, Some(&MirTy::I64))?;
            let array_ty = self.expr_ty(target, None).ok_or_else(|| {
                Diagnostic::error("E4008", "unknown indexed value type", item.target.span)
            })?;
            let elem = array_element_ty(&array_ty).ok_or_else(|| {
                Diagnostic::error(
                    "E4008",
                    "index assignment requires an array",
                    item.target.span,
                )
            })?;
            let rhs = self.lower_expr(&item.value, Some(&elem))?;
            let value = if item.op == AssignOp::Assign {
                rhs
            } else {
                let op = match item.op {
                    AssignOp::AddAssign => BinOp::Add,
                    AssignOp::SubAssign => BinOp::Sub,
                    AssignOp::MulAssign => BinOp::Mul,
                    AssignOp::DivAssign => BinOp::Div,
                    AssignOp::RemAssign => BinOp::Rem,
                    AssignOp::Assign => unreachable!(),
                };
                let current = self.temp();
                self.emit(MirInstr::ArrayGet {
                    dst: current,
                    ty: elem.clone(),
                    array,
                    index,
                });
                let dst = self.temp();
                self.emit(MirInstr::Binary {
                    dst,
                    ty: elem.clone(),
                    op,
                    lhs: current,
                    rhs,
                    checked: elem.is_integer() && op.is_checked(),
                });
                dst
            };
            // Arrays keep their element references for the lifetime of the
            // buffer; a stored value retains its carried maps so releasing the
            // source local cannot dangle. Overwritten elements are
            // intentionally leaked (v0.5 M23C 37th/38th slices).
            let mut value = value;
            if item.op == AssignOp::Assign {
                self.mark_object_arg_escape(&item.value);
                self.mark_array_escape(&item.value);
                let owned = self.element_owned(&item.value, &elem);
                value = self.store_carried_value(value, &elem, owned);
            }
            self.ensure_unique_array(array, &elem);
            self.emit(MirInstr::ArraySet {
                ty: elem,
                array,
                index,
                value,
            });
            return Ok(());
        }
        let (addr, ty) = self.lower_place(&item.target)?;
        let rhs = self.lower_expr(&item.value, Some(&ty))?;
        let mut value = if item.op == AssignOp::Assign {
            rhs
        } else {
            let op = match item.op {
                AssignOp::AddAssign => BinOp::Add,
                AssignOp::SubAssign => BinOp::Sub,
                AssignOp::MulAssign => BinOp::Mul,
                AssignOp::DivAssign => BinOp::Div,
                AssignOp::RemAssign => BinOp::Rem,
                AssignOp::Assign => unreachable!(),
            };
            let current = self.temp();
            self.emit(MirInstr::Load {
                dst: current,
                ty: ty.clone(),
                ptr: addr,
            });
            let dst = self.temp();
            self.emit(MirInstr::Binary {
                dst,
                ty: ty.clone(),
                op,
                lhs: current,
                rhs,
                checked: ty.is_integer() && op.is_checked(),
            });
            dst
        };
        // A borrowed `String` right-hand side aliases its owned sources;
        // mark them leak-safe. A fresh concatenation/conversion copies its
        // operands and needs no escape (v0.6.16).
        if matches!(ty, MirTy::String) && !self.allocates_string(&item.value) {
            self.mark_string_escape_aliases(&item.value);
        }
        // Assignment is a value copy as well: `xs = ys` must not alias the
        // target's shell with `ys` (M24 third slice). Map arrays clone only a
        // borrowed source so the constructor's buffer reference transfers.
        if !self.is_map_array(&ty)
            && !self.is_agg_array(&ty)
            && !self.fresh_array_shell_expr(&item.value)
        {
            // A fresh array literal or direct call result already owns the
            // shell the binding takes over; cloning it would leak the original
            // (v0.5 M23C 43rd/67th slices).
            value = self.clone_array_value(value, &ty);
        }
        let target_field = match &item.target.kind {
            ExprKind::Field { receiver, field } => Some((receiver.as_ref(), field.name.clone())),
            _ => None,
        };
        let target_name = match &item.target.kind {
            ExprKind::Path(path) if path.segments.len() == 1 => {
                Some(path.segments[0].name.clone())
            }
            _ => None,
        };
        let mut nested_field_replaced = false;
        if self.is_map_value(&ty) && item.op == AssignOp::Assign {
            // A borrowed source adds one owner. A struct field keeps the
            // reference in the owning binding's snapshot; a `var` local
            // replaces (and releases) its previous owner. An owned source
            // (for example `Map::new()`) transfers its reference.
            if !self.map_expr_owned(&item.value) {
                self.emit_map_retain(value);
            }
            match &target_field {
                Some((receiver, field_name)) => {
                    if !self.update_struct_map_snapshot(
                        receiver,
                        field_name,
                        value,
                        &ty,
                    ) {
                        // A nested field target (`s.inner.m`) cannot rewrite the
                        // root snapshot; the root escapes (leak-safe).
                        self.mark_struct_escape(&item.target);
                    }
                }
                None => {
                    let old = self.temp();
                    self.emit(MirInstr::Load {
                        dst: old,
                        ty: ty.clone(),
                        ptr: addr,
                    });
                    self.emit_map_release_value(old);
                }
            }
        } else if item.op == AssignOp::Assign
            && (self.aggregate_carries_map(&ty)
                || self.is_object_value(&ty)
                || self.is_array_value(&ty))
        {
            if self.is_agg_array(&ty) && !self.value_expr_owned(&item.value, &ty) {
                self.mark_agg_array_escape(&item.value);
            }
            if let Some((receiver, field_name)) = &target_field {
                let replaced = self.try_replace_nested_field(
                    receiver,
                    field_name,
                    &ty,
                    addr,
                    &item.value,
                );
                if replaced {
                    // The old nested subtree was released and the new fresh
                    // constructor's slots registered; keep the root releasable
                    // (v0.5 M23C 53rd slice).
                    nested_field_replaced = true;
                    self.mark_object_arg_escape(&item.value);
                    self.mark_array_escape(&item.value);
                    let owned = self.value_expr_owned(&item.value, &ty);
                    value = self.store_carried_value(value, &ty, owned);
                } else {
                    // The container owns a leaked-safe reference; mutable
                    // struct sources escape. The assigned-to root only keeps
                    // the whole-binding escape for `Map`-carrying types (its
                    // map leaf snapshot is root-owned) and non-object targets;
                    // an object field without carried `Map` is dropped from
                    // the nested ledger below by `mark_nested_escape(target)`
                    // so the root and sibling slots still release (v0.5 M23C
                    // 61st slice).
                    self.mark_object_arg_escape(&item.value);
                    if !(self.is_object_value(&ty)
                        && !self.aggregate_carries_map(&ty))
                    {
                        self.mark_struct_escape(&item.target);
                    }
                    self.mark_array_escape(&item.value);
                    let owned = self.value_expr_owned(&item.value, &ty);
                    value = self.store_carried_value(value, &ty, owned);
                }
            } else if let Some(name) = &target_name {
                if let Some((
                    slot,
                    old_ty,
                    old_agg,
                    old_escaped,
                    old_obj,
                    old_shell,
                )) = self.lookup_agg_var(name)
                {
                    let owned_obj = self.fresh_object_expr(&item.value)
                        && self.is_object_value(&ty);
                    if self.is_object_value(&ty)
                        && !owned_obj
                        && direct_path_name(&item.value).is_some()
                    {
                        self.mark_struct_escape(&item.value);
                    }
                    let tracked = self.aggregate_carries_map(&ty) || owned_obj;
                    let owned = self.value_expr_owned(&item.value, &ty);
                    let owned_shell =
                        self.shell_owned_expr(&item.value, &ty, tracked);
                    let (stored, kind) = if tracked {
                        self.setup_agg_binding(&ty, value, owned, item.span)
                    } else {
                        (value, AggKind::None)
                    };
                    value = stored;
                    let old_walk = matches!(old_agg, AggKind::Array);
                    let old_snapshots = match old_agg {
                        AggKind::Struct(snapshots) => snapshots,
                        _ => Vec::new(),
                    };
                    // An assignment to a binding declared outside the enclosing
                    // `if`/`while`/`for`/`match` body is path-dependent: other
                    // branches reaching later statements may still hold the
                    // borrowed original. Never release the old value on such a
                    // path and keep the binding leak-safe (v0.5 M23C 42nd
                    // slice).
                    let outer_control = self.binding_is_outer(name);
                    if !old_escaped && !outer_control {
                        let (old_nested, old_nested_escaped) =
                            self.agg_nested_state(slot);
                        self.release_agg_slot(
                            slot,
                            &old_ty,
                            &old_snapshots,
                            old_obj,
                            old_shell,
                            old_walk,
                            &old_nested,
                            old_nested_escaped,
                        );
                    }
                    // A fresh constructor initializer transfers its nested
                    // object slots to the reassigned binding (v0.5 M23C 52nd
                    // slice); borrowed sources and call results register none.
                    let nested = if owned_obj {
                        self.owned_nested_slots(&item.value, &ty)
                    } else {
                        OwnedNested::default()
                    };
                    if let Some(info) = self.lookup_var_mut(name) {
                        info.agg = kind.clone();
                        info.escaped = outer_control;
                        info.owned_obj = owned_obj;
                        info.owned_shell = owned_shell;
                        info.nested_owned = !nested.slots.is_empty();
                    }
                    self.update_agg_binding(
                        slot,
                        ty.clone(),
                        &kind,
                        owned_obj,
                        owned_shell,
                        matches!(kind, AggKind::Array),
                        nested.slots,
                    );
                    if outer_control {
                        self.mark_agg_escaped(slot);
                    }
                }
            }
        }
        // Reassigning an owned `String` local releases its previous value
        // once the right-hand side is computed; a borrowed new value drops
        // the release registration (v0.6.16).
        if item.op == AssignOp::Assign
            && matches!(ty, MirTy::String)
            && target_field.is_none()
        {
            if let Some(name) = &target_name {
                if let Some(info) = self.lookup_var(name) {
                    let slot = info.slot;
                    let owned_str = info.owned_str;
                    let escaped = info.escaped;
                    let new_owned = self.fresh_string_expr(&item.value);
                    // A uniquely owned `String` can release its old value on
                    // every reassignment, including writes to outer bindings
                    // inside control-flow bodies: the release and store happen
                    // in the same block, and a borrowed new value simply drops
                    // the ownership registration (leak-safe, never dangling)
                    // (v0.6.16).
                    if owned_str
                        && !escaped
                        && !self.string_prescan_escaped.contains(name)
                    {
                        let old = self.load_slot_value(slot, &ty);
                        self.emit_string_release_value(old);
                    }
                    if owned_str {
                        if let Some(info) = self.lookup_var_mut(name) {
                            info.owned_str = new_owned;
                            info.escaped = false;
                        }
                        self.update_str_binding(slot, new_owned, false);
                    }
                }
            }
        }
        if let Some((_, _)) = &target_field {
            if !nested_field_replaced {
                // Non-replaced field writes keep the written field's nested
                // shells leak-safe (v0.5 M23C 49th/53rd/55th slices).
                self.mark_nested_escape(&item.target);
            }
        }
        self.emit(MirInstr::Store {
            ty,
            ptr: addr,
            value,
        });
        Ok(())
    }

    /// Lower an lvalue to its address and value type.
    fn lower_place(&mut self, expr: &Expr) -> Result<(VReg, MirTy), Diagnostic> {
        match &expr.kind {
            ExprKind::Path(path) => {
                let Some(name) = path.last() else {
                    return Err(Diagnostic::error(
                        "E3001",
                        "empty assignment target",
                        expr.span,
                    ));
                };
                let Some(info) = self.lookup_var(&name.name) else {
                    return Err(Diagnostic::error(
                        "E3001",
                        format!("`{}` is not defined in MIR lowering", name.name),
                        expr.span,
                    ));
                };
                let slot = info.slot;
                let ty = info.ty.clone();
                let addr = self.emit_stack_addr(slot, ty.clone(), expr.span);
                Ok((addr, ty))
            }
            ExprKind::Field { receiver, field } => {
                let saved_suppress = self.suppress_nested_escape;
                self.suppress_nested_escape = true;
                let base_result = self.lower_expr(receiver, None);
                self.suppress_nested_escape = saved_suppress;
                let mut base = base_result?;
                let mut base_ty = self.actual_ty(receiver).ok_or_else(|| {
                    Diagnostic::error("E4008", "unknown field receiver type", expr.span)
                })?;
                // A `&Struct` receiver is the address of a slot holding the
                // heap pointer (`ptr<ptr<struct>>`); load once to reach the
                // struct before applying the field offset.
                if let MirTy::Ptr(inner) = &base_ty {
                    if matches!(inner.as_ref(), MirTy::Ptr(inner2) if matches!(inner2.as_ref(), MirTy::Struct(_)))
                    {
                        let loaded = self.temp();
                        self.emit(MirInstr::Load {
                            dst: loaded,
                            ty: (**inner).clone(),
                            ptr: base,
                        });
                        base = loaded;
                        base_ty = (**inner).clone();
                    }
                }
                let MirTy::Ptr(inner) = &base_ty else {
                    return Err(Diagnostic::error(
                        "E4008",
                        "field assignment requires a struct receiver",
                        expr.span,
                    ));
                };
                let MirTy::Struct(type_name) = inner.as_ref() else {
                    return Err(Diagnostic::error(
                        "E4008",
                        "field assignment requires a struct receiver",
                        expr.span,
                    ));
                };
                let offset = self
                    .decls
                    .field_offset(type_name, &field.name)
                    .ok_or_else(|| {
                        Diagnostic::error(
                            "E4008",
                            format!("unknown field `{}` on `{type_name}`", field.name),
                            expr.span,
                        )
                    })?;
                let subst = self.field_subst_name(type_name);
                let field_ty = self
                    .decls
                    .field_type(type_name, &field.name)
                    .map(|ty| self.resolve_type_expr_subst(ty, &subst))
                    .transpose()
                    .map_err(|message| Diagnostic::error("E4008", message, expr.span))?
                    .unwrap_or(MirTy::I64);
                let addr = self.temp();
                self.emit(MirInstr::PtrOffset {
                    dst: addr,
                    ty: MirTy::ptr(field_ty.clone()),
                    base,
                    offset,
                });
                Ok((addr, field_ty))
            }
            ExprKind::Index { target, index } => {
                let array = self.lower_expr(target, None)?;
                let index = self.lower_expr(index, Some(&MirTy::I64))?;
                let array_ty = self
                    .expr_ty(target, None)
                    .ok_or_else(|| Diagnostic::error("E4008", "unknown array type", expr.span))?;
                let elem = array_element_ty(&array_ty).ok_or_else(|| {
                    Diagnostic::error("E4008", "index assignment requires an array", expr.span)
                })?;
                // The array element address is not modelled explicitly yet.
                // Element assignments (`xs[i] = v` and `xs[i] += v`) are
                // handled by `lower_assign` through `ArrayGet`/`ArraySet`;
                // taking the address of an element still fails closed.
                let _ = (array, index, elem);
                Err(Diagnostic::error(
                    "E4008",
                    "cannot take the address of an array element in MIR lowering",
                    expr.span,
                ))
            }
            _ => Err(Diagnostic::error(
                "E4008",
                "unsupported assignment target in MIR lowering",
                expr.span,
            )),
        }
    }

    fn lower_if(&mut self, item: &IfStmt) -> Result<(), Diagnostic> {
        let join = self.new_block();
        self.lower_if_into(item, join)?;
        self.switch_to(join);
        Ok(())
    }

    fn lower_if_into(&mut self, item: &IfStmt, join: BlockId) -> Result<(), Diagnostic> {
        let cond = self.lower_expr(&item.cond, Some(&MirTy::Bool))?;
        let then_block = self.new_block();
        let else_block = self.new_block();
        self.terminate(Terminator::CondBr {
            cond,
            then_block,
            else_block,
        });

        self.switch_to(then_block);
        self.control_depths.push(self.scopes.len());
        self.lower_block(&item.then_block, true)?;
        self.control_depths.pop();
        if !self.is_terminated() {
            self.terminate(Terminator::Goto(join));
        }

        self.switch_to(else_block);
        match &item.else_branch {
            None => {
                if !self.is_terminated() {
                    self.terminate(Terminator::Goto(join));
                }
            }
            Some(ElseBranch::Else(block)) => {
                self.control_depths.push(self.scopes.len());
                self.lower_block(block, true)?;
                self.control_depths.pop();
                if !self.is_terminated() {
                    self.terminate(Terminator::Goto(join));
                }
            }
            Some(ElseBranch::ElseIf(nested)) => {
                self.lower_if_into(nested, join)?;
            }
        }
        Ok(())
    }

    fn lower_while(&mut self, item: &WhileStmt) -> Result<(), Diagnostic> {
        let cond_block = self.new_block();
        let body_block = self.new_block();
        let exit_block = self.new_block();
        self.terminate(Terminator::Goto(cond_block));
        self.switch_to(cond_block);
        let cond = self.lower_expr(&item.cond, Some(&MirTy::Bool))?;
        self.terminate(Terminator::CondBr {
            cond,
            then_block: body_block,
            else_block: exit_block,
        });
        self.switch_to(body_block);
        self.loops.push(LoopContext {
            break_block: exit_block,
            continue_block: cond_block,
            scope_depth: self.scope_frames.len(),
        });
        self.control_depths.push(self.scopes.len());
        self.lower_block(&item.body, true)?;
        self.control_depths.pop();
        self.loops.pop();
        if !self.is_terminated() {
            self.terminate(Terminator::Goto(cond_block));
        }
        self.switch_to(exit_block);
        Ok(())
    }

    fn lower_for(&mut self, item: &ForStmt) -> Result<(), Diagnostic> {
        let Some(end) = &item.range_end else {
            return self.lower_for_iterable(item);
        };
        let start_value = self.lower_expr(&item.iter, Some(&MirTy::I64))?;
        let end_value = self.lower_expr(end, Some(&MirTy::I64))?;
        self.push_scope();
        let slot = self.alloc_user_slot(MirTy::I64, item.var.name.clone());
        self.scopes.last_mut().expect("scope").insert(
            item.var.name.clone(),
            VarInfo {
                slot,
                ty: MirTy::I64,
                owned_map: false,
                agg: AggKind::None,
                escaped: false,
                owned_obj: false,
                owned_shell: false,
                nested_owned: false,
                        owned_str: false,
            },
        );
        let var_addr = self.emit_stack_addr(slot, MirTy::I64, item.span);
        self.emit(MirInstr::Store {
            ty: MirTy::I64,
            ptr: var_addr,
            value: start_value,
        });

        let cond_block = self.new_block();
        let body_block = self.new_block();
        let increment_block = self.new_block();
        let exit_block = self.new_block();
        self.terminate(Terminator::Goto(cond_block));

        self.switch_to(cond_block);
        let var_addr = self.emit_stack_addr(slot, MirTy::I64, item.span);
        let current = self.temp();
        self.emit(MirInstr::Load {
            dst: current,
            ty: MirTy::I64,
            ptr: var_addr,
        });
        let cond = self.temp();
        self.emit(MirInstr::Compare {
            dst: cond,
            ty: MirTy::I64,
            pred: CmpPred::Lt,
            lhs: current,
            rhs: end_value,
        });
        self.terminate(Terminator::CondBr {
            cond,
            then_block: body_block,
            else_block: exit_block,
        });

        self.switch_to(body_block);
        self.loops.push(LoopContext {
            break_block: exit_block,
            continue_block: increment_block,
            scope_depth: self.scope_frames.len(),
        });
        self.control_depths.push(self.scopes.len());
        self.lower_block(&item.body, true)?;
        self.control_depths.pop();
        self.loops.pop();
        if !self.is_terminated() {
            self.terminate(Terminator::Goto(increment_block));
        }

        self.switch_to(increment_block);
        let var_addr = self.emit_stack_addr(slot, MirTy::I64, item.span);
        let current = self.temp();
        self.emit(MirInstr::Load {
            dst: current,
            ty: MirTy::I64,
            ptr: var_addr,
        });
        let one = self.temp();
        self.emit(MirInstr::Const {
            dst: one,
            ty: MirTy::I64,
            value: Const::Int(1),
        });
        let next = self.temp();
        self.emit(MirInstr::Binary {
            dst: next,
            ty: MirTy::I64,
            op: BinOp::Add,
            lhs: current,
            rhs: one,
            checked: true,
        });
        let var_addr = self.emit_stack_addr(slot, MirTy::I64, item.span);
        self.emit(MirInstr::Store {
            ty: MirTy::I64,
            ptr: var_addr,
            value: next,
        });
        self.terminate(Terminator::Goto(cond_block));

        self.switch_to(exit_block);
        self.pop_scope();
        Ok(())
    }

    /// `for (x in array)` — index-based iteration so the element type can be
    /// loaded with an explicit `array_get`.
    fn lower_for_iterable(&mut self, item: &ForStmt) -> Result<(), Diagnostic> {
        let mut array = self.lower_expr(&item.iter, None)?;
        let mut array_ty = self
            .expr_ty(&item.iter, None)
            .ok_or_else(|| Diagnostic::error("E4008", "unknown iterable type", item.iter.span))?;
        // `for (x in &array)` iterates through a reference: load the array
        // pointer once before the loop.
        if let MirTy::Ptr(inner) = array_ty.clone() {
            if matches!(inner.as_ref(), MirTy::Ptr(elem)
                if matches!(elem.as_ref(), MirTy::Array(_) | MirTy::ArrayN(_, _)))
            {
                let loaded = self.temp();
                let loaded_ty = inner.as_ref().clone();
                self.emit(MirInstr::Load {
                    dst: loaded,
                    ty: loaded_ty.clone(),
                    ptr: array,
                });
                array = loaded;
                array_ty = loaded_ty;
            }
        }
        let elem_ty = array_element_ty(&array_ty).ok_or_else(|| {
            Diagnostic::error("E4008", "`for` requires an array iterable", item.iter.span)
        })?;
        // A directly constructed iterable (`for (x in [..])`) or direct call
        // result (`for (x in f())`, v0.5 M23C 67th slice) produces a fresh
        // 16-byte shell that no source binding owns. Track it in a hidden
        // scope so every exit releases the buffer reference and shell through
        // the existing aggregate path. `&array`, indirect calls and payload
        // extraction aliases stay leak-safe.
        let mut iter_shell = false;
        if self.is_array_value(&array_ty) && self.fresh_array_shell_expr(&item.iter) {
            self.push_scope();
            let iter_slot = self.alloc_slot(
                array_ty.clone(),
                format!("{}_iter", item.var.name),
            );
            let (stored, kind) =
                self.setup_agg_binding(&array_ty, array, true, item.span);
            let iter_addr = self.emit_stack_addr(iter_slot, array_ty.clone(), item.span);
            self.emit(MirInstr::Store {
                ty: array_ty.clone(),
                ptr: iter_addr,
                value: stored,
            });
            self.record_agg_binding(
                iter_slot,
                array_ty.clone(),
                &kind,
                false,
                true,
                matches!(kind, AggKind::Array),
                Vec::new(),
            );
            iter_shell = true;
        }
        let len = self.temp();
        self.emit(MirInstr::ArrayLen {
            dst: len,
            ty: MirTy::I64,
            array,
        });

        self.push_scope();
        let index_slot = self.alloc_slot(MirTy::I64, format!("{}_index", item.var.name));
        let var_slot = self.alloc_user_slot(elem_ty.clone(), item.var.name.clone());
        self.scopes.last_mut().expect("scope").insert(
            item.var.name.clone(),
            VarInfo {
                slot: var_slot,
                ty: elem_ty.clone(),
                owned_map: false,
                agg: AggKind::None,
                escaped: false,
                owned_obj: false,
                owned_shell: false,
                nested_owned: false,
                        owned_str: false,
            },
        );
        let zero = self.temp();
        self.emit(MirInstr::Const {
            dst: zero,
            ty: MirTy::I64,
            value: Const::Int(0),
        });
        let index_addr = self.emit_stack_addr(index_slot, MirTy::I64, item.span);
        self.emit(MirInstr::Store {
            ty: MirTy::I64,
            ptr: index_addr,
            value: zero,
        });

        let cond_block = self.new_block();
        let body_block = self.new_block();
        let increment_block = self.new_block();
        let exit_block = self.new_block();
        self.terminate(Terminator::Goto(cond_block));

        self.switch_to(cond_block);
        let index_addr = self.emit_stack_addr(index_slot, MirTy::I64, item.span);
        let current = self.temp();
        self.emit(MirInstr::Load {
            dst: current,
            ty: MirTy::I64,
            ptr: index_addr,
        });
        let cond = self.temp();
        self.emit(MirInstr::Compare {
            dst: cond,
            ty: MirTy::I64,
            pred: CmpPred::Lt,
            lhs: current,
            rhs: len,
        });
        self.terminate(Terminator::CondBr {
            cond,
            then_block: body_block,
            else_block: exit_block,
        });

        self.switch_to(body_block);
        let index_addr = self.emit_stack_addr(index_slot, MirTy::I64, item.span);
        let current = self.temp();
        self.emit(MirInstr::Load {
            dst: current,
            ty: MirTy::I64,
            ptr: index_addr,
        });
        let value = self.temp();
        self.emit(MirInstr::ArrayGet {
            dst: value,
            ty: elem_ty.clone(),
            array,
            index: current,
        });
        let var_addr = self.emit_stack_addr(var_slot, elem_ty.clone(), item.span);
        self.emit(MirInstr::Store {
            ty: elem_ty.clone(),
            ptr: var_addr,
            value,
        });
        self.loops.push(LoopContext {
            break_block: exit_block,
            continue_block: increment_block,
            scope_depth: self.scope_frames.len(),
        });
        self.control_depths.push(self.scopes.len());
        self.lower_block(&item.body, true)?;
        self.control_depths.pop();
        self.loops.pop();
        if !self.is_terminated() {
            self.terminate(Terminator::Goto(increment_block));
        }

        self.switch_to(increment_block);
        let index_addr = self.emit_stack_addr(index_slot, MirTy::I64, item.span);
        let current = self.temp();
        self.emit(MirInstr::Load {
            dst: current,
            ty: MirTy::I64,
            ptr: index_addr,
        });
        let one = self.temp();
        self.emit(MirInstr::Const {
            dst: one,
            ty: MirTy::I64,
            value: Const::Int(1),
        });
        let next = self.temp();
        self.emit(MirInstr::Binary {
            dst: next,
            ty: MirTy::I64,
            op: BinOp::Add,
            lhs: current,
            rhs: one,
            checked: true,
        });
        let index_addr = self.emit_stack_addr(index_slot, MirTy::I64, item.span);
        self.emit(MirInstr::Store {
            ty: MirTy::I64,
            ptr: index_addr,
            value: next,
        });
        self.terminate(Terminator::Goto(cond_block));

        self.switch_to(exit_block);
        self.pop_scope();
        if iter_shell {
            // Release the hidden iterable shell after the loop's own scope.
            // `break` lands here too, and `return` paths already released it
            // through `release_aggs_for_return`.
            self.pop_scope();
        }
        Ok(())
    }

    fn lower_match(&mut self, item: &MatchStmt) -> Result<(), Diagnostic> {
        let scrutinee = self.lower_expr(&item.scrutinee, None)?;
        let scrutinee_ty = self
            .expr_ty(&item.scrutinee, None)
            .ok_or_else(|| Diagnostic::error("E4008", "unknown match value type", item.span))?;
        let scrutinee_ast_ty = self.table.get(&item.scrutinee);
        // An `Option<String>`/`Result<String, _>` scrutinee backed by an owned
        // enum block transfers its success `String` payload to the extracted
        // arm binding (v0.6.18).
        let scrutinee_string_carrier_owned = is_option_result_string_ty(&scrutinee_ty)
            && (self.fresh_object_expr(&item.scrutinee)
                || self.carrier_path_owned(&item.scrutinee));
        // Extracting from a named owned carrier variable keeps the variable
        // (and its block) alive: retain the payload so repeated matches and
        // the variable's later uses stay valid (v0.6.18).
        let scrutinee_string_carrier_retain = is_option_result_string_ty(&scrutinee_ty)
            && !self.fresh_object_expr(&item.scrutinee)
            && self.carrier_path_owned(&item.scrutinee);
        // A temporary fresh `Option`/`Result` enum block only supplies the
        // tag test and payload copy for this match; free it once the matched
        // arm has extracted its payload bindings (v0.6.18).
        let free_match_scrutinee = option_result_enum_base(&scrutinee_ty).is_some()
            && self.fresh_object_expr(&item.scrutinee);
        // Payload bindings alias nested objects owned by the scrutinee; drop
        // only the payload slot subtrees bound by arm patterns (v0.5 M23C
        // 49th/56th slices).
        self.mark_match_nested_escape(
            &item.scrutinee,
            scrutinee_ast_ty.as_ref(),
            &item.arms,
        );
        let join = self.new_block();
        let mut has_default = false;

        let arm_count = item.arms.len();
        for (index, arm) in item.arms.iter().enumerate() {
            let is_last = index + 1 == arm_count;
            let body_block = self.new_block();
            let next_block = if is_last {
                None
            } else {
                Some(self.new_block())
            };
            let mut payload_bindings: Vec<(String, MirTy, u32, VReg, Option<SlotId>, bool)> =
                Vec::new();
            let mut nested_chain: Option<(Vec<Pattern>, Vec<MirTy>)> = None;

            match &arm.pattern {
                None
                | Some(Pattern {
                    kind: PatternKind::Wildcard,
                    ..
                }) => {
                    has_default = true;
                    self.terminate(Terminator::Goto(body_block));
                }
                Some(pattern) => match &pattern.kind {
                    PatternKind::Wildcard => {
                        has_default = true;
                        self.terminate(Terminator::Goto(body_block));
                    }
                    PatternKind::Literal(literal) => {
                        let literal_value = self.lower_expr(literal, Some(&scrutinee_ty))?;
                        let cond = self.temp();
                        self.emit(MirInstr::Compare {
                            dst: cond,
                            ty: scrutinee_ty.clone(),
                            pred: CmpPred::Eq,
                            lhs: scrutinee,
                            rhs: literal_value,
                        });
                        let fallthrough = next_block.unwrap_or_else(|| self.new_block());
                        self.terminate(Terminator::CondBr {
                            cond,
                            then_block: body_block,
                            else_block: fallthrough,
                        });
                    }
                    PatternKind::None => {
                        let tag = self.temp();
                        self.emit(MirInstr::EnumTag {
                            dst: tag,
                            ty: MirTy::I64,
                            value: scrutinee,
                        });
                        let one = self.temp();
                        self.emit(MirInstr::Const {
                            dst: one,
                            ty: MirTy::I64,
                            value: Const::Int(1),
                        });
                        let cond = self.temp();
                        self.emit(MirInstr::Compare {
                            dst: cond,
                            ty: MirTy::I64,
                            pred: CmpPred::Eq,
                            lhs: tag,
                            rhs: one,
                        });
                        let fallthrough = next_block.unwrap_or_else(|| self.new_block());
                        self.terminate(Terminator::CondBr {
                            cond,
                            then_block: body_block,
                            else_block: fallthrough,
                        });
                    }
                    PatternKind::Variant { name, args } => {
                        let enum_name = match &scrutinee_ty {
                            MirTy::Ptr(inner) => match inner.as_ref() {
                                MirTy::Enum(name) => name.clone(),
                                _ => {
                                    return Err(Diagnostic::error(
                                        "E4008",
                                        "match on a non-enum value",
                                        pattern.span,
                                    ))
                                }
                            },
                            _ => {
                                return Err(Diagnostic::error(
                                    "E4008",
                                    "match on a non-enum value",
                                    pattern.span,
                                ))
                            }
                        };
                        let tag_value =
                            self.decls.enum_tag(&enum_name, &name.name).ok_or_else(|| {
                                Diagnostic::error(
                                    "E4008",
                                    format!("unknown variant `{}` for `{enum_name}`", name.name),
                                    pattern.span,
                                )
                            })?;
                        if let Some(arg_patterns) = args {
                            let payload_types = self
                                .variant_payload_types(
                                    &enum_name,
                                    &name.name,
                                    scrutinee_ast_ty.as_ref(),
                                )
                                .ok_or_else(|| {
                                    Diagnostic::error(
                                        "E4008",
                                        format!(
                                            "cannot determine payload types for `{enum_name}::{}` in MIR lowering",
                                            name.name
                                        ),
                                        pattern.span,
                                    )
                                })?;
                            if payload_types.len() != arg_patterns.len() {
                                return Err(Diagnostic::error(
                                    "E4008",
                                    format!(
                                        "variant `{}` binds {} payload(s), expected {}",
                                        name.name,
                                        arg_patterns.len(),
                                        payload_types.len()
                                    ),
                                    pattern.span,
                                ));
                            }
                            let has_nested = arg_patterns.iter().enumerate().any(|(index, arg)| {
                                self.pattern_is_nested(arg, &payload_types[index])
                            });
                            if has_nested {
                                nested_chain = Some((arg_patterns.clone(), payload_types));
                            } else {
                                for (payload_index, arg) in arg_patterns.iter().enumerate() {
                                    match &arg.kind {
                                        PatternKind::Variant {
                                            name: binding,
                                            args: None,
                                        } => payload_bindings.push((
                                            binding.name.clone(),
                                            payload_types[payload_index].clone(),
                                            payload_index as u32,
                                            scrutinee,
                                            None,
                                            scrutinee_string_carrier_owned
                                                && tag_value == 0
                                                && matches!(
                                                    payload_types[payload_index],
                                                    MirTy::String
                                                ),
                                        )),
                                        PatternKind::Wildcard => {}
                                        _ => {
                                            return Err(Diagnostic::error(
                                                "E4008",
                                                "nested match payload patterns are not yet supported by MIR lowering (M18 initial cut)",
                                                arg.span,
                                            ))
                                        }
                                    }
                                }
                            }
                        }
                        let tag = self.temp();
                        self.emit(MirInstr::EnumTag {
                            dst: tag,
                            ty: MirTy::I64,
                            value: scrutinee,
                        });
                        let expected = self.temp();
                        self.emit(MirInstr::Const {
                            dst: expected,
                            ty: MirTy::I64,
                            value: Const::Int(tag_value as i64),
                        });
                        let cond = self.temp();
                        self.emit(MirInstr::Compare {
                            dst: cond,
                            ty: MirTy::I64,
                            pred: CmpPred::Eq,
                            lhs: tag,
                            rhs: expected,
                        });
                        let fallthrough = next_block.unwrap_or_else(|| self.new_block());
                        match nested_chain.take() {
                            Some((arg_patterns, payload_types)) => {
                                let cont = self.new_block();
                                self.terminate(Terminator::CondBr {
                                    cond,
                                    then_block: cont,
                                    else_block: fallthrough,
                                });
                                self.switch_to(cont);
                                self.lower_pattern_args(
                                    &arg_patterns,
                                    scrutinee,
                                    &payload_types,
                                    body_block,
                                    fallthrough,
                                    &mut payload_bindings,
                                )?;
                            }
                            None => {
                                self.terminate(Terminator::CondBr {
                                    cond,
                                    then_block: body_block,
                                    else_block: fallthrough,
                                });
                            }
                        }
                    }
                    PatternKind::Error => {
                        return Err(Diagnostic::error(
                            "E4008",
                            "invalid match pattern",
                            pattern.span,
                        ));
                    }
                },
            }

            self.switch_to(body_block);
            self.push_scope();
            for (
                binding,
                ty,
                payload_index,
                payload_source,
                prebound,
                owned_str_payload,
            ) in payload_bindings
            {
                let slot = match prebound {
                    Some(slot) => slot,
                    None => {
                        let mut value = self.temp();
                        self.emit(MirInstr::EnumPayload {
                            dst: value,
                            ty: ty.clone(),
                            value: payload_source,
                            index: payload_index,
                        });
                        if owned_str_payload && scrutinee_string_carrier_retain {
                            value = self.call_value(
                                "tess_str_retain",
                                vec![value],
                                MirTy::String,
                            );
                        }
                        let slot = self.alloc_user_slot(ty.clone(), binding.clone());
                        let address = self.emit_stack_addr(slot, ty.clone(), arm.span);
                        self.emit(MirInstr::Store {
                            ty: ty.clone(),
                            ptr: address,
                            value,
                        });
                        slot
                    }
                };
                // A payload binding is borrowed from the scrutinee: a direct
                // `Map` adds one owner, aggregates retain/clone their carried
                // maps (v0.5 M23C 38th slice).
                let value = self.load_slot_value(slot, &ty);
                let owned_map = self.is_map_value(&ty);
                if owned_map {
                    self.emit_map_retain(value);
                }
                let composite = self.aggregate_carries_map(&ty);
                let mut agg = AggKind::None;
                if composite {
                    let (stored, kind) = self.setup_agg_binding(&ty, value, false, arm.span);
                    agg = kind;
                    if stored != value {
                        let address = self.emit_stack_addr(slot, ty.clone(), arm.span);
                        self.emit(MirInstr::Store {
                            ty: ty.clone(),
                            ptr: address,
                            value: stored,
                        });
                    }
                }
                self.scopes.last_mut().expect("scope").insert(
                    binding,
                    VarInfo {
                        slot,
                        ty: ty.clone(),
                        owned_map,
                        agg: agg.clone(),
                        escaped: false,
                        owned_obj: false,
                        owned_shell: false,
                        nested_owned: false,
                        owned_str: owned_str_payload,
                    },
                );
                if owned_str_payload {
                    if let Some(frame) = self.scope_frames.last_mut() {
                        frame.strings.push(StrBinding {
                            slot,
                            escaped: false,
                        });
                    }
                }
                if owned_map {
                    if let Some(frame) = self.scope_frames.last_mut() {
                        frame.maps.push((slot, ty.clone()));
                    }
                }
                if !matches!(agg, AggKind::None) {
                    self.record_agg_binding(
                        slot,
                        ty.clone(),
                        &agg,
                        false,
                        false,
                        false,
                        Vec::new(),
                    );
                }
            }
            if free_match_scrutinee {
                self.call_void("tess_free", vec![scrutinee]);
            }
            self.control_depths.push(self.scopes.len());
            self.lower_block(&arm.body, true)?;
            self.control_depths.pop();
            self.pop_scope();
            if !self.is_terminated() {
                self.terminate(Terminator::Goto(join));
            }

            match next_block {
                Some(next) => self.switch_to(next),
                None => break,
            }
        }

        if !has_default {
            // Exhaustiveness is the checker's job; the final fallthrough is
            // unreachable.
            if !self.is_terminated() {
                self.terminate(Terminator::Unreachable);
            }
        }
        self.switch_to(join);
        Ok(())
    }

    /// Whether a payload pattern needs its own variant test (v0.5 M23C
    /// twenty-fourth slice). A `Variant` with args is always nested; a bare
    /// identifier is a nested unit variant only when the payload type is a
    /// source-declared enum with that variant — otherwise it stays a binding,
    /// matching the single-level pattern rules.
    fn pattern_is_nested(&self, pattern: &Pattern, ty: &MirTy) -> bool {
        match &pattern.kind {
            PatternKind::Variant { args: Some(_), .. } => true,
            PatternKind::Variant { name, args: None } => {
                let MirTy::Ptr(inner) = ty else {
                    return false;
                };
                let MirTy::Enum(enum_name) = inner.as_ref() else {
                    return false;
                };
                self.decls
                    .enums
                    .get(base_type_name(enum_name))
                    .is_some_and(|definition| {
                        definition
                            .variants
                            .iter()
                            .any(|(variant, _)| variant == &name.name)
                    })
            }
            _ => false,
        }
    }

    /// Materialise one payload binding at the point it is matched (v0.5 M23C
    /// twenty-fourth slice). The store belongs to the chain block so the arm
    /// body only needs the stack slot — this keeps definitions textually
    /// before every use, which the structural verifier requires.
    fn bind_payload(
        &mut self,
        name: &str,
        ty: &MirTy,
        index: u32,
        value: VReg,
        span: Span,
        bindings: &mut Vec<(String, MirTy, u32, VReg, Option<SlotId>, bool)>,
    ) -> Result<(), Diagnostic> {
        let payload = self.temp();
        self.emit(MirInstr::EnumPayload {
            dst: payload,
            ty: ty.clone(),
            value,
            index,
        });
        let slot = self.alloc_user_slot(ty.clone(), name.to_string());
        let address = self.emit_stack_addr(slot, ty.clone(), span);
        self.emit(MirInstr::Store {
            ty: ty.clone(),
            ptr: address,
            value: payload,
        });
        bindings.push((name.to_string(), ty.clone(), index, value, Some(slot), false));
        Ok(())
    }

    /// Lower the argument patterns of a matched variant (v0.5 M23C
    /// twenty-fourth slice). Bindings are stored immediately; nested variant
    /// arguments extract their payload and recurse, with trailing arguments
    /// continuing in a fresh block.
    fn lower_pattern_args(
        &mut self,
        arg_patterns: &[Pattern],
        value: VReg,
        payload_types: &[MirTy],
        success: BlockId,
        fail: BlockId,
        bindings: &mut Vec<(String, MirTy, u32, VReg, Option<SlotId>, bool)>,
    ) -> Result<(), Diagnostic> {
        for (payload_index, arg) in arg_patterns.iter().enumerate() {
            if self.pattern_is_nested(arg, &payload_types[payload_index]) {
                let payload = self.temp();
                self.emit(MirInstr::EnumPayload {
                    dst: payload,
                    ty: payload_types[payload_index].clone(),
                    value,
                    index: payload_index as u32,
                });
                let has_trailing = payload_index + 1 < arg_patterns.len();
                let next_success = if has_trailing {
                    self.new_block()
                } else {
                    success
                };
                self.lower_pattern_chain(
                    payload,
                    &payload_types[payload_index],
                    arg,
                    next_success,
                    fail,
                    bindings,
                )?;
                if !has_trailing {
                    return Ok(());
                }
                self.switch_to(next_success);
            } else {
                match &arg.kind {
                    PatternKind::Variant {
                        name: binding,
                        args: None,
                    } => self.bind_payload(
                        &binding.name,
                        &payload_types[payload_index],
                        payload_index as u32,
                        value,
                        arg.span,
                        bindings,
                    )?,
                    PatternKind::Wildcard => {}
                    _ => {
                        return Err(Diagnostic::error(
                            "E4008",
                            "nested match payload patterns must be variant patterns",
                            arg.span,
                        ))
                    }
                }
            }
        }
        self.terminate(Terminator::Goto(success));
        Ok(())
    }

    /// Recursively test one nested variant pattern (v0.5 M23C twenty-fourth
    /// slice). On success control continues at `success`; a mismatched tag
    /// jumps to `fail` (the arm's fallthrough).
    fn lower_pattern_chain(
        &mut self,
        value: VReg,
        ty: &MirTy,
        pattern: &Pattern,
        success: BlockId,
        fail: BlockId,
        bindings: &mut Vec<(String, MirTy, u32, VReg, Option<SlotId>, bool)>,
    ) -> Result<(), Diagnostic> {
        let PatternKind::Variant { name, args } = &pattern.kind else {
            return Err(Diagnostic::error(
                "E4008",
                "invalid nested match pattern",
                pattern.span,
            ));
        };
        let enum_name = match ty {
            MirTy::Ptr(inner) => match inner.as_ref() {
                MirTy::Enum(enum_name) => enum_name.clone(),
                _ => {
                    return Err(Diagnostic::error(
                        "E4008",
                        "match on a non-enum value",
                        pattern.span,
                    ))
                }
            },
            _ => {
                return Err(Diagnostic::error(
                    "E4008",
                    "match on a non-enum value",
                    pattern.span,
                ))
            }
        };
        let tag_value = self.decls.enum_tag(&enum_name, &name.name).ok_or_else(|| {
            Diagnostic::error(
                "E4008",
                format!("unknown variant `{}` for `{enum_name}`", name.name),
                pattern.span,
            )
        })?;
        let payload_types = self
            .variant_payload_types(&enum_name, &name.name, None)
            .ok_or_else(|| {
                Diagnostic::error(
                    "E4008",
                    format!(
                        "cannot determine payload types for `{enum_name}::{}` in MIR lowering",
                        name.name
                    ),
                    pattern.span,
                )
            })?;
        if let Some(arg_patterns) = args {
            if payload_types.len() != arg_patterns.len() {
                return Err(Diagnostic::error(
                    "E4008",
                    format!(
                        "variant `{}` binds {} payload(s), expected {}",
                        name.name,
                        arg_patterns.len(),
                        payload_types.len()
                    ),
                    pattern.span,
                ));
            }
        }
        let tag = self.temp();
        self.emit(MirInstr::EnumTag {
            dst: tag,
            ty: MirTy::I64,
            value,
        });
        let expected = self.temp();
        self.emit(MirInstr::Const {
            dst: expected,
            ty: MirTy::I64,
            value: Const::Int(tag_value as i64),
        });
        let cond = self.temp();
        self.emit(MirInstr::Compare {
            dst: cond,
            ty: MirTy::I64,
            pred: CmpPred::Eq,
            lhs: tag,
            rhs: expected,
        });
        if let Some(arg_patterns) = args {
            let cont = self.new_block();
            self.terminate(Terminator::CondBr {
                cond,
                then_block: cont,
                else_block: fail,
            });
            self.switch_to(cont);
            self.lower_pattern_args(
                arg_patterns,
                value,
                &payload_types,
                success,
                fail,
                bindings,
            )?;
        } else {
            self.terminate(Terminator::CondBr {
                cond,
                then_block: success,
                else_block: fail,
            });
        }
        Ok(())
    }

    // -- expressions -------------------------------------------------------

    fn lower_expr(&mut self, expr: &Expr, hint: Option<&MirTy>) -> Result<VReg, Diagnostic> {
        match &expr.kind {
            ExprKind::Int(raw) => self.lower_int(raw, expr.span, hint),
            ExprKind::Float(raw) => self.lower_float(raw, expr.span, hint),
            ExprKind::Str(text) => {
                let dst = self.temp();
                self.emit(MirInstr::Const {
                    dst,
                    ty: MirTy::String,
                    value: Const::Str(text.clone()),
                });
                Ok(dst)
            }
            ExprKind::Char(value) => {
                let dst = self.temp();
                self.emit(MirInstr::Const {
                    dst,
                    ty: MirTy::Char,
                    value: Const::Char(*value),
                });
                Ok(dst)
            }
            ExprKind::Bool(value) => {
                let dst = self.temp();
                self.emit(MirInstr::Const {
                    dst,
                    ty: MirTy::Bool,
                    value: Const::Bool(*value),
                });
                Ok(dst)
            }
            ExprKind::Unit => {
                let dst = self.temp();
                self.emit(MirInstr::Const {
                    dst,
                    ty: MirTy::Unit,
                    value: Const::Unit,
                });
                Ok(dst)
            }
            ExprKind::None => {
                let ty = self
                    .expr_ty(expr, hint)
                    .ok_or_else(|| Diagnostic::error("E4008", "unknown `None` type", expr.span))?;
                let dst = self.temp();
                self.emit(MirInstr::EnumNew {
                    dst,
                    ty,
                    tag: 1,
                    payload: Vec::new(),
                });
                Ok(dst)
            }
            ExprKind::SelfExpr => self.load_var("self", expr.span),
            ExprKind::Path(path) => {
                let Some(last) = path.last() else {
                    return Err(Diagnostic::error("E3001", "empty path", expr.span));
                };
                if self.lookup_var(&last.name).is_some() {
                    return self.load_var(&last.name, expr.span);
                }
                if path.segments.len() >= 2 {
                    let enum_name = path.segments[path.segments.len() - 2].name.clone();
                    if let Some(tag) = self.decls.enum_tag(&enum_name, &last.name) {
                        let ty = self.expr_ty(expr, hint).ok_or_else(|| {
                            Diagnostic::error(
                                "E4008",
                                "unknown enum variant type in MIR lowering",
                                expr.span,
                            )
                        })?;
                        let dst = self.temp();
                        self.emit(MirInstr::EnumNew {
                            dst,
                            ty,
                            tag,
                            payload: Vec::new(),
                        });
                        return Ok(dst);
                    }
                }
                if let Some((ty_expr, value)) = self.decls.consts.get(&last.name).cloned() {
                    let ty = self.resolve_type_expr(&ty_expr).map_err(|message| {
                        Diagnostic::error(
                            "E4008",
                            format!("constant `{}`: {message}", last.name),
                            expr.span,
                        )
                    })?;
                    return self.lower_expr(&value, Some(&ty));
                }
                Err(Diagnostic::error(
                    "E4008",
                    format!(
                        "function or constant value `{}` is not supported as a first-class MIR value yet",
                        last.name
                    ),
                    expr.span,
                ))
            }
            ExprKind::Call { callee, args } => self.lower_call(expr, callee, args),
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => self.lower_method_call(expr, receiver, &method.name, args),
            ExprKind::Field { receiver, field } => self.lower_field(expr, receiver, &field.name),
            ExprKind::Index { target, index } => self.lower_index(expr, target, index),
            ExprKind::Unary { op, operand } => self.lower_unary(expr, *op, operand),
            ExprKind::Binary { left, op, right } => self.lower_binary(expr, left, *op, right),
            ExprKind::Cast {
                expr: inner,
                ty,
                unchecked,
            } => self.lower_cast(expr, inner, ty, *unchecked),
            ExprKind::Try(inner) => self.lower_try(expr, inner),
            ExprKind::Array(elements) => self.lower_array(expr, elements),
            ExprKind::ArrayRepeat { elem, len } => self.lower_array_repeat(expr, elem, len),
            ExprKind::StructLiteral { ty, fields } => {
                self.lower_struct_literal(expr, ty, fields, hint)
            }
            ExprKind::Lambda { params, ret, body } => self.lower_lambda(expr, params, ret, body),
            ExprKind::Paren(inner) => self.lower_expr(inner, hint),
            ExprKind::UnsafeBlock(block) => {
                self.unsafe_depth += 1;
                self.lower_block(block, true)?;
                self.unsafe_depth -= 1;
                let dst = self.temp();
                self.emit(MirInstr::Const {
                    dst,
                    ty: MirTy::Unit,
                    value: Const::Unit,
                });
                Ok(dst)
            }
            ExprKind::Error => Err(Diagnostic::error(
                "E4008",
                "erroneous expression",
                expr.span,
            )),
        }
    }

    fn lower_int(
        &mut self,
        raw: &str,
        span: Span,
        hint: Option<&MirTy>,
    ) -> Result<VReg, Diagnostic> {
        let (value, suffix) = parse_int_literal(raw).ok_or_else(|| {
            Diagnostic::error("E1004", format!("invalid integer literal `{raw}`"), span)
        })?;
        let ty = match suffix {
            Some(int) => int_ty(int),
            None => match hint {
                Some(ty) if ty.is_integer() => ty.clone(),
                _ => MirTy::I64,
            },
        };
        let dst = self.temp();
        let value = match (&ty, value) {
            (MirTy::U8 | MirTy::U16 | MirTy::U32 | MirTy::U64, value) => Const::UInt(value as u64),
            (_, value) => Const::Int(value as i64),
        };
        self.emit(MirInstr::Const { dst, ty, value });
        Ok(dst)
    }

    fn lower_float(
        &mut self,
        raw: &str,
        span: Span,
        hint: Option<&MirTy>,
    ) -> Result<VReg, Diagnostic> {
        let (value, suffix) = parse_float_literal(raw).ok_or_else(|| {
            Diagnostic::error("E1004", format!("invalid float literal `{raw}`"), span)
        })?;
        let ty = match suffix {
            Some(FloatTy::F32) => MirTy::F32,
            Some(FloatTy::F64) => MirTy::F64,
            None => match hint {
                Some(ty) if ty.is_float() => ty.clone(),
                _ => MirTy::F64,
            },
        };
        let dst = self.temp();
        let value = match ty {
            MirTy::F32 => Const::Float32((value as f32).to_bits()),
            _ => Const::Float64(value.to_bits()),
        };
        self.emit(MirInstr::Const { dst, ty, value });
        Ok(dst)
    }

    fn lower_call(
        &mut self,
        expr: &Expr,
        callee: &Expr,
        args: &[Expr],
    ) -> Result<VReg, Diagnostic> {
        // `format` and `assert` need AST-level handling (template splitting and
        // control flow), so they are intercepted before the arguments are
        // lowered.
        if let ExprKind::Path(path) = &callee.kind {
            if path.segments.len() == 1 {
                let name = path.segments[0].name.as_str();
                if crate::check::is_unsafe_builtin(name) {
                    return self.lower_unsafe_builtin(expr, name, args);
                }
                match name {
                    "format" => return self.lower_format(expr, args),
                    "assert" => return self.lower_assert(expr, args),
                    _ => {}
                }
            }
            // Built-in `Error::new(message)` constructs the v0.3 runtime
            // record `{i64 code, TessStr *message}` (M22G cdylib exports).
            if path.segments.len() == 2
                && path.segments[0].name == "Error"
                && path.segments[1].name == "new"
            {
                if args.len() != 1 {
                    return Err(Diagnostic::error(
                        "E4002",
                        "`Error::new` expects 1 argument",
                        expr.span,
                    ));
                }
                let message = self.lower_expr(&args[0], Some(&MirTy::String))?;
                let code = self.temp();
                self.emit(MirInstr::Const {
                    dst: code,
                    ty: MirTy::I64,
                    value: Const::Int(0),
                });
                let dst = self.temp();
                self.emit(MirInstr::StructNew {
                    dst,
                    ty: MirTy::ptr(MirTy::Struct("Error".to_string())),
                    fields: vec![code, message],
                });
                return Ok(dst);
            }
            // `Map<K, V>::new()` is the static form of the built-in opaque map
            // (v0.5 M23C thirtieth slice). The checker records the resolved map
            // type for `expr`, so lowering delegates to the module-qualified
            // path and stays instruction-identical to `map::new()`.
            if path.segments.len() == 2
                && path.segments[0].name == "Map"
                && path.segments[1].name == "new"
            {
                if let Some(lowered) = self.lower_std_map(expr, "new", args)? {
                    return Ok(lowered);
                }
            }
            // Built-in standard library functions. A user file module named
            // like a builtin collapses to a single canonical segment during
            // module rewriting, so a two-segment `<module>::<fn>` path is
            // always the builtin. Non-root modules rewrite the alias to
            // `<module>__m<unit>` (M23C), which `builtin_std_module` folds
            // back to the canonical name.
            if path.segments.len() == 2 {
                if let Some(module) = builtin_std_module(&path.segments[0].name) {
                    let function = path.segments[1].name.as_str();
                    let lowered = match module {
                        "fs" => self.lower_std_fs(expr, function, args)?,
                        "process" => self.lower_std_process(expr, function, args)?,
                        "cli" => self.lower_std_cli(expr, function, args)?,
                        "path" => self.lower_std_path(expr, function, args)?,
                        "string" => self.lower_std_string(expr, function, args)?,
                        "io" => self.lower_std_io(expr, function, args)?,
                        "dynlib" => self.lower_std_dynlib(expr, function, args)?,
                        "vec" => self.lower_std_vec(expr, function, args)?,
                        "map" => self.lower_std_map(expr, function, args)?,
                        "json" => self.lower_std_json(expr, function, args)?,
                        _ => None,
                    };
                    if let Some(lowered) = lowered {
                        return Ok(lowered);
                    }
                }
            }
        }
        let ret = self
            .expr_ty(expr, None)
            .ok_or_else(|| Diagnostic::error("E4008", "unknown call result type", expr.span))?;
        // Generic free-function call: infer type arguments from the concrete
        // argument types, lower one specialization and emit a direct call
        // (M23C 27th slice). All other generic shapes stay closed.
        if let ExprKind::Path(path) = &callee.kind {
            if path.segments.len() == 1 {
                let name = path.segments[0].name.as_str();
                if let Some(function) = self.decls.generic_functions.get(name).cloned() {
                    let mut arg_tys = Vec::with_capacity(args.len());
                    for arg in args {
                        let Some(actual) = self.expr_ty(arg, None) else {
                            return Err(Diagnostic::error(
                                "E4008",
                                format!(
                                    "cannot infer type arguments for generic function `{name}`"
                                ),
                                expr.span,
                            ));
                        };
                        arg_tys.push(actual);
                    }
                    let Some(subst) = infer_generic_subst(&function, &arg_tys) else {
                        return Err(Diagnostic::error(
                            "E4008",
                            format!(
                                "cannot infer type arguments for generic function `{name}`"
                            ),
                            expr.span,
                        ));
                    };
                    let hints = {
                        let saved = std::mem::replace(&mut self.generic_subst, subst.clone());
                        let hints = function
                            .params
                            .iter()
                            .map(|param| {
                                param
                                    .ty
                                    .as_ref()
                                    .and_then(|ty| self.resolve_type_expr(ty).ok())
                            })
                            .collect::<Vec<_>>();
                        self.generic_subst = saved;
                        hints
                    };
                    let symbol = self.instantiate_generic(&function, subst, expr.span)?;
                    let mut lowered_args = Vec::with_capacity(args.len());
                    for (arg, hint) in args.iter().zip(hints.iter()) {
                        lowered_args.push(self.lower_expr(arg, hint.as_ref())?);
                    }
                    // Generic calls may store or return their arguments, so
                    // they need the same escape marking as ordinary calls and
                    // the bootstrap's up-front marking (v0.5 M23C 64th slice).
                    for arg in args {
                        self.mark_object_arg_escape(arg);
                        self.mark_agg_array_escape(arg);
                        self.mark_array_escape(arg);
                    }
                    let fresh_shells = self.fresh_array_arg_shells(args, &lowered_args);
                    let fresh_maps = self.fresh_map_arg_values(args, &lowered_args);
                    let dst = if matches!(ret, MirTy::Unit) {
                        None
                    } else {
                        Some(self.temp())
                    };
                    self.emit(MirInstr::Call {
                        dst,
                        symbol,
                        args: lowered_args,
                        ret: ret.clone(),
                    });
                    self.release_arg_shells(fresh_shells);
                    self.release_map_args(fresh_maps);
                    return Ok(match dst {
                        Some(dst) => dst,
                        None => {
                            let dst = self.temp();
                            self.emit(MirInstr::Const {
                                dst,
                                ty: MirTy::Unit,
                                value: Const::Unit,
                            });
                            dst
                        }
                    });
                }
            }
            // Generic associated (`Type::method`) call: monomorphise on demand
            // (M23C 33rd slice). Handled before the argument list is lowered so
            // substituted parameter types can hint the arguments.
            if path.segments.len() >= 2 {
                let joined = path
                    .segments
                    .iter()
                    .map(|segment| segment.name.as_str())
                    .collect::<Vec<_>>()
                    .join("::");
                if let Some((type_name, function)) =
                    self.decls.generic_methods.get(&joined).cloned()
                {
                    let mut arg_tys = Vec::with_capacity(args.len());
                    for arg in args {
                        arg_tys.push(self.expr_ty(arg, None));
                    }
                    let Some(subst) =
                        infer_generic_method_subst(&function, &arg_tys, Some(&ret))
                    else {
                        return Err(Diagnostic::error(
                            "E4008",
                            format!(
                                "cannot infer type arguments for generic method `{}`",
                                function.name.name
                            ),
                            expr.span,
                        ));
                    };
                    let hints = {
                        let saved = std::mem::replace(&mut self.generic_subst, subst.clone());
                        let hints = function
                            .params
                            .iter()
                            .map(|param| {
                                param
                                    .ty
                                    .as_ref()
                                    .and_then(|ty| self.resolve_type_expr(ty).ok())
                            })
                            .collect::<Vec<_>>();
                        self.generic_subst = saved;
                        hints
                    };
                    let symbol =
                        self.instantiate_generic_method(&type_name, &function, subst, expr.span)?;
                    let mut lowered_args = Vec::with_capacity(args.len());
                    for (arg, hint) in args.iter().zip(hints.iter()) {
                        lowered_args.push(self.lower_expr(arg, hint.as_ref())?);
                    }
                    for arg in args {
                        self.mark_object_arg_escape(arg);
                        self.mark_agg_array_escape(arg);
                        self.mark_array_escape(arg);
                    }
                    let fresh_shells = self.fresh_array_arg_shells(args, &lowered_args);
                    let fresh_maps = self.fresh_map_arg_values(args, &lowered_args);
                    let dst = if matches!(ret, MirTy::Unit) {
                        None
                    } else {
                        Some(self.temp())
                    };
                    self.emit(MirInstr::Call {
                        dst,
                        symbol,
                        args: lowered_args,
                        ret: ret.clone(),
                    });
                    self.release_arg_shells(fresh_shells);
                    self.release_map_args(fresh_maps);
                    return Ok(match dst {
                        Some(dst) => dst,
                        None => {
                            let dst = self.temp();
                            self.emit(MirInstr::Const {
                                dst,
                                ty: MirTy::Unit,
                                value: Const::Unit,
                            });
                            dst
                        }
                    });
                }
                // Impl-level generic associated call (`Box::make` for
                // `impl<T> Box<T>`): infer impl and method parameters from the
                // concrete arguments (v0.5 M23C 34th slice).
                let type_base = path.segments[path.segments.len() - 2].name.clone();
                let method_name = path.segments.last().map(|segment| segment.name.clone());
                if let Some(method_name) = method_name {
                    if let Some(definition) = self
                        .decls
                        .impl_generic_methods
                        .get(&type_base)
                        .and_then(|methods| {
                            methods
                                .iter()
                                .find(|def| def.method.name.name == method_name)
                                .cloned()
                        })
                    {
                        let mut arg_tys = Vec::with_capacity(args.len());
                        for arg in args {
                            arg_tys.push(self.expr_ty(arg, None));
                        }
                        let Some(subst) = Self::infer_impl_method_subst(
                            &definition.method,
                            &definition.impl_generics,
                            &HashMap::new(),
                            &arg_tys,
                            Some(&ret),
                        ) else {
                            return Err(Diagnostic::error(
                                "E4008",
                                format!(
                                    "cannot infer type arguments for generic method `{method_name}`"
                                ),
                                expr.span,
                            ));
                        };
                        let self_name = match self
                            .resolve_type_expr_subst(&definition.self_ty, &subst)
                        {
                            Ok(MirTy::Ptr(inner)) => match *inner {
                                MirTy::Struct(name) | MirTy::Enum(name) => name,
                                _ => String::new(),
                            },
                            _ => String::new(),
                        };
                        if self_name.is_empty() {
                            return Err(Diagnostic::error(
                                "E4008",
                                format!(
                                    "cannot determine the self type for method `{method_name}`"
                                ),
                                expr.span,
                            ));
                        }
                        let hints = {
                            let saved = std::mem::replace(&mut self.generic_subst, subst.clone());
                            let hints = definition
                                .method
                                .params
                                .iter()
                                .map(|param| {
                                    param
                                        .ty
                                        .as_ref()
                                        .and_then(|ty| self.resolve_type_expr(ty).ok())
                                })
                                .collect::<Vec<_>>();
                            self.generic_subst = saved;
                            hints
                        };
                        let symbol = self.instantiate_impl_generic_method(
                            &type_base,
                            &self_name,
                            &definition.method,
                            &definition.impl_generics,
                            subst,
                            &definition.trait_subst,
                            expr.span,
                        )?;
                        let mut lowered_args = Vec::with_capacity(args.len());
                        for (arg, hint) in args.iter().zip(hints.iter()) {
                            lowered_args.push(self.lower_expr(arg, hint.as_ref())?);
                        }
                        for arg in args {
                            self.mark_object_arg_escape(arg);
                            self.mark_agg_array_escape(arg);
                            self.mark_array_escape(arg);
                        }
                        let fresh_shells = self.fresh_array_arg_shells(args, &lowered_args);
                        let fresh_maps = self.fresh_map_arg_values(args, &lowered_args);
                        let dst = if matches!(ret, MirTy::Unit) {
                            None
                        } else {
                            Some(self.temp())
                        };
                        self.emit(MirInstr::Call {
                            dst,
                            symbol,
                            args: lowered_args,
                            ret: ret.clone(),
                        });
                        self.release_arg_shells(fresh_shells);
                        self.release_map_args(fresh_maps);
                        return Ok(match dst {
                            Some(dst) => dst,
                            None => {
                                let dst = self.temp();
                                self.emit(MirInstr::Const {
                                    dst,
                                    ty: MirTy::Unit,
                                    value: Const::Unit,
                                });
                                dst
                            }
                        });
                    }
                }
            }
        }
        let mut lowered_args = Vec::with_capacity(args.len());
        for arg in args {
            lowered_args.push(self.lower_expr(arg, None)?);
        }
        // A `some`/`ok` constructor owns its `String` payload (v0.6.18):
        // capture whether the argument transfers an already-owned reference
        // before escape marking below taints the local.
        let mut string_ctor_payload = false;
        let mut string_ctor_transfer = false;
        if let ExprKind::Path(path) = &callee.kind {
            if path.segments.len() == 1
                && matches!(path.segments[0].name.as_str(), "some" | "ok")
                && args.len() == 1
                && self.expr_ty(&args[0], None) == Some(MirTy::String)
            {
                string_ctor_payload = true;
                string_ctor_transfer = self.string_arg_owned_transfer(&args[0]);
            }
        }
        // User calls borrow their arguments; a mutable struct source may be
        // stored by the callee, so its snapshot must not be released. An
        // aggregate array may be copied or returned by the callee, so it
        // escapes as well (M23C 40th slice).
        for arg in args {
            self.mark_object_arg_escape(arg);
            self.mark_agg_array_escape(arg);
            self.mark_array_escape(arg);
        }

        match &callee.kind {
            ExprKind::Path(path) => {
                // `Type::Variant(args)` is an enum constructor, not a call.
                if path.segments.len() >= 2 {
                    let variant = path.segments.last().map(|segment| segment.name.clone());
                    let enum_name = path.segments[path.segments.len() - 2].name.clone();
                    if let Some(variant) = variant {
                        if let Some(tag) = self.decls.enum_tag(&enum_name, &variant) {
                            for arg in args {
                                self.mark_object_arg_escape(arg);
                                self.mark_agg_array_escape(arg);
                                self.mark_array_escape(arg);
                            }
                            self.retain_carried_args(args, &mut lowered_args);
                            let dst = self.temp();
                            self.emit(MirInstr::EnumNew {
                                dst,
                                ty: ret.clone(),
                                tag,
                                payload: lowered_args,
                            });
                            return Ok(dst);
                        }
                    }
                }
                if path.segments.len() == 1 {
                    let name = path.segments[0].name.as_str();
                    let tag = match name {
                        "some" | "ok" => Some(0u32),
                        "err" => Some(1u32),
                        _ => None,
                    };
                    if let Some(tag) = tag {
                        if lowered_args.len() != 1 {
                            return Err(Diagnostic::error(
                                "E4002",
                                format!("`{name}` expects 1 argument"),
                                expr.span,
                            ));
                        }
                        for arg in args {
                            self.mark_object_arg_escape(arg);
                            self.mark_agg_array_escape(arg);
                            self.mark_array_escape(arg);
                        }
                        self.retain_carried_args(args, &mut lowered_args);
                        // A borrowed `String` payload gains its own reference
                        // so every `some`/`ok` carrier hands out owned
                        // payloads (v0.6.18); an already-owned argument moves.
                        if tag == 0 && string_ctor_payload && !string_ctor_transfer {
                            let kept = self.call_value(
                                "tess_str_retain",
                                vec![lowered_args[0]],
                                MirTy::String,
                            );
                            lowered_args[0] = kept;
                        }
                        let dst = self.temp();
                        self.emit(MirInstr::EnumNew {
                            dst,
                            ty: ret.clone(),
                            tag,
                            payload: lowered_args,
                        });
                        return Ok(dst);
                    }
                }
                // A single-segment path that names a local binding is a call
                // through a function-pointer value, not a free function (M23C
                // 26th slice). Arguments are already lowered, so lower the
                // callee now, matching the generic indirect-call order.
                if path.segments.len() == 1 && self.lookup_var(&path.segments[0].name).is_some() {
                    let callee_reg = self.lower_expr(callee, None)?;
                    let params = args
                        .iter()
                        .map(|arg| self.expr_ty(arg, None).unwrap_or(MirTy::I64))
                        .collect::<Vec<_>>();
                    let fresh_shells = self.fresh_array_arg_shells(args, &lowered_args);
                    let fresh_maps = self.fresh_map_arg_values(args, &lowered_args);
                    let dst = if matches!(ret, MirTy::Unit) {
                        None
                    } else {
                        Some(self.temp())
                    };
                    self.emit(MirInstr::CallIndirect {
                        dst,
                        callee: callee_reg,
                        args: lowered_args,
                        params,
                        ret: ret.clone(),
                    });
                    self.release_arg_shells(fresh_shells);
                    self.release_map_args(fresh_maps);
                    return Ok(match dst {
                        Some(dst) => dst,
                        None => {
                            let dst = self.temp();
                            self.emit(MirInstr::Const {
                                dst,
                                ty: MirTy::Unit,
                                value: Const::Unit,
                            });
                            dst
                        }
                    });
                }
                let mut symbol = call_symbol(path, self.decls);
                // Static methods (`Type::new`) after module rewriting: map the
                // call path to the `tess_m_<Type>_<method>` symbol defined by
                // lowering the impl block (M23A bootstrap sources).
                let joined = path
                    .segments
                    .iter()
                    .map(|segment| segment.name.as_str())
                    .collect::<Vec<_>>()
                    .join("::");
                if let Some(mapped) = self.decls.methods.get(&joined) {
                    symbol = mapped.clone();
                }
                // Extern declarations resolve to `tess_fn_<name>` because they
                // live in the declaration table; look them up by both the
                // canonical symbol and the bare source name.
                let bare = path
                    .segments
                    .last()
                    .map(|segment| segment.name.as_str())
                    .unwrap_or_default();
                let extern_key = path
                    .segments
                    .iter()
                    .map(|segment| segment.name.as_str())
                    .collect::<Vec<_>>()
                    .join("::");
                if let Some(mapped) = self
                    .decls
                    .extern_functions
                    .get(&extern_key)
                    .or_else(|| self.decls.extern_functions.get(bare))
                {
                    symbol = mapped.clone();
                } else if let Some(mapped) = self
                    .extern_symbols
                    .get(&symbol)
                    .or_else(|| self.extern_symbols.get(bare))
                {
                    symbol = mapped.clone();
                }
                let fresh_shells = self.fresh_array_arg_shells(args, &lowered_args);
                let fresh_maps = self.fresh_map_arg_values(args, &lowered_args);
                let is_builtin_io = matches!(
                    symbol.as_str(),
                    "print" | "eprint" | "eprintln"
                );
                let io_string_args: Vec<VReg> = if is_builtin_io {
                    args.iter()
                        .zip(lowered_args.iter())
                        .filter(|(arg, _)| self.allocates_string(arg))
                        .map(|(_, value)| *value)
                        .collect()
                } else {
                    Vec::new()
                };
                let dst = if matches!(ret, MirTy::Unit) {
                    None
                } else {
                    Some(self.temp())
                };
                self.emit(MirInstr::Call {
                    dst,
                    symbol,
                    args: lowered_args,
                    ret: ret.clone(),
                });
                self.release_arg_shells(fresh_shells);
                self.release_map_args(fresh_maps);
                // Built-in console output borrows its argument only; a fresh
                // String temporary can be released right after the write
                // (v0.6.16).
                for value in io_string_args {
                    self.emit_string_release_value(value);
                }
                Ok(match dst {
                    Some(dst) => dst,
                    None => {
                        let dst = self.temp();
                        self.emit(MirInstr::Const {
                            dst,
                            ty: MirTy::Unit,
                            value: Const::Unit,
                        });
                        dst
                    }
                })
            }
            _ => {
                let callee_reg = self.lower_expr(callee, None)?;
                let params = args
                    .iter()
                    .map(|arg| self.expr_ty(arg, None).unwrap_or(MirTy::I64))
                    .collect::<Vec<_>>();
                let fresh_shells = self.fresh_array_arg_shells(args, &lowered_args);
                let fresh_maps = self.fresh_map_arg_values(args, &lowered_args);
                let dst = if matches!(ret, MirTy::Unit) {
                    None
                } else {
                    Some(self.temp())
                };
                self.emit(MirInstr::CallIndirect {
                    dst,
                    callee: callee_reg,
                    args: lowered_args,
                    params,
                    ret: ret.clone(),
                });
                self.release_arg_shells(fresh_shells);
                self.release_map_args(fresh_maps);
                Ok(dst.unwrap_or_else(|| {
                    let dst = self.temp();
                    self.emit(MirInstr::Const {
                        dst,
                        ty: MirTy::Unit,
                        value: Const::Unit,
                    });
                    dst
                }))
            }
        }
    }

    /// Lower the M21A unsafe memory intrinsics. The checker has already
    /// enforced argument counts and the `unsafe` context; lowering repeats the
    /// context check so direct `lower_program` callers cannot bypass it.
    fn lower_unsafe_builtin(
        &mut self,
        expr: &Expr,
        name: &str,
        args: &[Expr],
    ) -> Result<VReg, Diagnostic> {
        if self.unsafe_depth == 0 {
            return Err(Diagnostic::error(
                "E4008",
                format!("unsafe builtin `{name}` is only allowed inside an `unsafe` block"),
                expr.span,
            ));
        }
        let mut regs = Vec::with_capacity(args.len());
        for arg in args {
            regs.push(self.lower_expr(arg, None)?);
        }
        let expect = |count: usize| -> Result<(), Diagnostic> {
            if regs.len() == count {
                Ok(())
            } else {
                Err(Diagnostic::error(
                    "E4002",
                    format!("`{name}` expects {count} argument(s)"),
                    expr.span,
                ))
            }
        };
        let dst = self.temp();
        match name {
            "ptr_from_int" | "ptr_to_int" => {
                expect(1)?;
                self.emit(MirInstr::Copy {
                    dst,
                    ty: MirTy::I64,
                    src: regs[0],
                });
                Ok(dst)
            }
            "ptr_add" => {
                expect(2)?;
                self.emit(MirInstr::Binary {
                    dst,
                    ty: MirTy::I64,
                    op: BinOp::Add,
                    lhs: regs[0],
                    rhs: regs[1],
                    checked: false,
                });
                Ok(dst)
            }
            "load_u8" => {
                expect(1)?;
                let raw = self.temp();
                self.emit(MirInstr::Load {
                    dst: raw,
                    ty: MirTy::U8,
                    ptr: regs[0],
                });
                self.emit(MirInstr::Cast {
                    dst,
                    from: MirTy::U8,
                    to: MirTy::I64,
                    kind: CastKind::ZExt,
                    value: raw,
                });
                Ok(dst)
            }
            "load_i64" => {
                expect(1)?;
                self.emit(MirInstr::Load {
                    dst,
                    ty: MirTy::I64,
                    ptr: regs[0],
                });
                Ok(dst)
            }
            "store_u8" => {
                expect(2)?;
                let byte = self.temp();
                self.emit(MirInstr::Cast {
                    dst: byte,
                    from: MirTy::I64,
                    to: MirTy::U8,
                    kind: CastKind::Trunc,
                    value: regs[1],
                });
                self.emit(MirInstr::Store {
                    ty: MirTy::U8,
                    ptr: regs[0],
                    value: byte,
                });
                Ok(self.unit_temp())
            }
            "store_i64" => {
                expect(2)?;
                self.emit(MirInstr::Store {
                    ty: MirTy::I64,
                    ptr: regs[0],
                    value: regs[1],
                });
                Ok(self.unit_temp())
            }
            "memcpy" | "memmove" | "memset" => {
                expect(3)?;
                let instr = match name {
                    "memcpy" => MirInstr::MemCopy {
                        dst: regs[0],
                        src: regs[1],
                        len: regs[2],
                    },
                    "memmove" => MirInstr::MemMove {
                        dst: regs[0],
                        src: regs[1],
                        len: regs[2],
                    },
                    _ => MirInstr::MemSet {
                        dst: regs[0],
                        value: regs[1],
                        len: regs[2],
                    },
                };
                self.emit(instr);
                Ok(self.unit_temp())
            }
            _ => Err(Diagnostic::error(
                "E4008",
                format!("unsupported unsafe builtin `{name}`"),
                expr.span,
            )),
        }
    }

    fn unit_temp(&mut self) -> VReg {
        let dst = self.temp();
        self.emit(MirInstr::Const {
            dst,
            ty: MirTy::Unit,
            value: Const::Unit,
        });
        dst
    }

    fn lower_method_call(
        &mut self,
        expr: &Expr,
        receiver: &Expr,
        method: &str,
        args: &[Expr],
    ) -> Result<VReg, Diagnostic> {
        // A mutable struct argument may be stored by the method receiver;
        // never release its snapshot while the callee could alias it.
        for arg in args {
            self.mark_object_arg_escape(arg);
            self.mark_agg_array_escape(arg);
            self.mark_array_escape(arg);
        }
        // `Option`/`Result` payload accessors return an alias to one payload
        // slot only; mark that slot instead of the whole receiver ledger and
        // defer the field-read escape until the call is resolved (v0.5 M23C
        // 58th slice).
        let precise_payload = matches!(method, "unwrap" | "unwrap_err")
            && (self
                .expr_ty(receiver, None)
                .as_ref()
                .and_then(option_result_enum_base)
                .is_some()
                || self
                    .actual_ty(receiver)
                    .as_ref()
                    .and_then(option_result_enum_base)
                    .is_some());
        let saved_suppress = self.suppress_nested_escape;
        if precise_payload {
            self.suppress_nested_escape = true;
        }
        // Capture the outer temporary `Option`/`Result` enum block when a
        // chained built-in method receiver extracts a Map payload from a fresh
        // temporary constructor (v0.5 M23C 79th slice). The captured block is
        // freed after the Map payload reference is released.
        let chain_capture = self.fresh_payload_enum_expr(receiver).is_some()
            && self.expr_is_map(receiver)
            && self.map_expr_owned(receiver);
        let saved_capture = self.capture_payload_enum;
        let saved_captured = self.captured_payload_enum;
        if chain_capture {
            self.capture_payload_enum = true;
            self.captured_payload_enum = None;
        }
        let lowered_receiver = self.lower_expr(receiver, None);
        self.capture_payload_enum = saved_capture;
        let chain_enum = if chain_capture {
            self.captured_payload_enum.take()
        } else {
            None
        };
        self.captured_payload_enum = saved_captured;
        self.suppress_nested_escape = saved_suppress;
        let mut receiver_reg = lowered_receiver?;
        // Capture the outer temporary `Option`/`Result` enum block when this
        // discarded payload extraction owns a fresh constructor receiver
        // (v0.5 M23C 74th slice).
        if self.capture_payload_enum
            && args.is_empty()
            && matches!(method, "unwrap" | "unwrap_err")
            && self.is_option_result_expr(receiver)
            && self.fresh_object_expr(receiver)
        {
            self.captured_payload_enum = Some(receiver_reg);
        }
        let receiver_ty = self
            .expr_ty(receiver, None)
            .ok_or_else(|| Diagnostic::error("E4008", "unknown receiver type", expr.span))?;
        let mut receiver_actual = self
            .actual_ty(receiver)
            .unwrap_or_else(|| receiver_ty.clone());
        let ret = self
            .expr_ty(expr, None)
            .ok_or_else(|| Diagnostic::error("E4008", "unknown method result type", expr.span))?;
        if precise_payload {
            let tag = if method == "unwrap_err" { 1 } else { 0 };
            if !self.mark_nested_payload_escape(receiver, tag, 0) {
                self.mark_nested_escape(receiver);
                if self.is_object_value(&ret) {
                    self.mark_object_arg_escape(receiver);
                }
            }
        } else if self.is_object_value(&ret) {
            // A method returning a struct/enum value may hand back the receiver
            // itself; never free a tracked receiver that the result may alias
            // (v0.5 M23C 41st/59th slices).
            self.mark_object_arg_escape(receiver);
        }
        // Mutating array methods can copy a shared buffer; the tracked source
        // then escapes instead of walking elements that the copy still owns
        // (M23C 40th slice).
        if matches!(method, "push" | "set" | "sort") {
            self.mark_agg_array_escape(receiver);
        }
        // Built-in methods on `String`, arrays, primitive scalars and
        // `Option`/`Result` map onto runtime primitives / MIR instructions
        // instead of user-defined `tess_m_*` symbols.
        let fresh_receiver = self.fresh_array_shell_expr(receiver);
        if let Some(value) = self.lower_builtin_method(
            receiver_reg,
            &receiver_actual,
            method,
            args,
            &ret,
            expr.span,
            fresh_receiver,
        )? {
            // Release a caller-owned temporary `Map` receiver once the
            // built-in method returns (v0.5 M23C 78th slice). Map methods
            // return scalars, copied `Option` values or owning `[String]`
            // arrays (strings retained), so the result never aliases the
            // receiver map itself. Borrowed paths/fields/index projections and
            // non-fresh method results stay owned by their bindings.
            if self.expr_is_map(receiver) && self.map_expr_owned(receiver) {
                self.emit_map_release_value(receiver_reg);
                if let Some(enum_reg) = chain_enum {
                    self.call_void("tess_free", vec![enum_reg]);
                }
            }
            // Release a caller-owned temporary array receiver once a built-in
            // array method returns (v0.5 M23C 82nd/83rd/84th/86th/87th/88th/89th slices).
            // Fresh array literals/repeats, direct call/method results and
            // fresh temporary Option/Result payload extractions own their
            // 16-byte shell; `len`/`is_empty`/`contains` return only scalars,
            // `push`/`set`/`sort` mutate in place and return Unit, `pop` moves
            // the last element out and shrinks the buffer, and `slice` copies
            // into a fresh shell/buffer with retained elements, so no result
            // aliases the receiver. `get` releases only when the element is a
            // scalar, `String`, function pointer, direct `Map` or map-carrying
            // aggregate (both retain carried values on the hit path before the
            // buffer release) or aggregate object without `Map` leaves whose
            // payload never aliases receiver-reclaimed memory (84th/85th/86th/
            // 87th slices), or nested array whose extracted inner shell is
            // cloned on the hit path before the receiver frees its element
            // shells (88th slice), or `Json` handle whose process-lifetime node
            // never aliases the receiver buffer or shell (89th slice). Borrowed
            // paths/fields/index projections and
            // non-fresh receivers stay owned by their bindings.
            if matches!(
                method,
                "len" | "is_empty" | "contains" | "push" | "set" | "pop" | "sort" | "slice"
            ) && self.is_array_value(&receiver_actual)
                && self.fresh_array_shell_expr(receiver)
            {
                self.release_array_temp(receiver_reg, &receiver_actual);
            } else if method == "get"
                && self.is_array_value(&receiver_actual)
                && self.fresh_array_shell_expr(receiver)
                && self.array_get_release_safe(&receiver_actual)
            {
                self.release_array_temp(receiver_reg, &receiver_actual);
            }
            // Release the outer temporary `Option`/`Result` enum block of a
            // fresh constructor payload extraction outside a capture context
            // (v0.5 M23C 81st slice). The payload word was already extracted;
            // discarded statements and chained receivers keep their capture
            // path unchanged.
            if !self.capture_payload_enum
                && args.is_empty()
                && matches!(method, "unwrap" | "unwrap_err")
                && self.is_option_result_expr(receiver)
                && self.fresh_object_expr(receiver)
            {
                self.call_void("tess_free", vec![receiver_reg]);
            }
            return Ok(value);
        }
        // Auto-dereference built-in method receivers: `&String` is a pointer
        // to the string slot, and `&[T]` is a pointer to the array pointer.
        // Load once so `name.len()` / `xs.len()` reach the built-in dispatch
        // (M22G cdylib exports).
        if let MirTy::Ptr(inner) = &receiver_actual {
            let retry = match inner.as_ref() {
                MirTy::String => true,
                MirTy::Ptr(pointee) => matches!(
                    pointee.as_ref(),
                    MirTy::Array(_) | MirTy::ArrayN(_, _) | MirTy::Enum(_)
                ),
                _ => false,
            };
            if retry {
                let loaded = self.temp();
                self.emit(MirInstr::Load {
                    dst: loaded,
                    ty: (**inner).clone(),
                    ptr: receiver_reg,
                });
                if let Some(value) = self.lower_builtin_method(
                    loaded,
                    inner,
                    method,
                    args,
                    &ret,
                    expr.span,
                    false,
                )? {
                    return Ok(value);
                }
                receiver_reg = loaded;
                receiver_actual = (**inner).clone();
            }
        }
        // User methods take `&Self` / `&var Self`: pass the address of a slot
        // holding the receiver pointer (M23A bootstrap sources). The pointer
        // still refers to the same heap object, so field writes are visible.
        let symbol_ty = render_mir_ty_name(&receiver_ty);
        let mut self_arg = receiver_reg;
        // `self` inside a method is already a reference (`ptr<ptr<Struct>>`);
        // the checker reports its expression type as the dereferenced struct,
        // so only auto-ref a receiver that is still a struct value.
        let already_ref = matches!(
            &receiver_actual,
            MirTy::Ptr(inner)
                if matches!(
                    inner.as_ref(),
                    MirTy::Ptr(boxed)
                        if matches!(boxed.as_ref(), MirTy::Struct(_) | MirTy::Enum(_))
                )
        );
        if !already_ref {
            if let MirTy::Ptr(inner) = &receiver_actual {
                if matches!(inner.as_ref(), MirTy::Struct(_) | MirTy::Enum(_)) {
                    let slot = self.alloc_slot(receiver_actual.clone(), "self".to_string());
                    let address = self.emit_stack_addr(slot, receiver_actual.clone(), expr.span);
                    self.emit(MirInstr::Store {
                        ty: receiver_actual.clone(),
                        ptr: address,
                        value: receiver_reg,
                    });
                    self_arg = address;
                }
            }
        }
        // Generic impl method: monomorphise on demand and emit a direct call
        // (M23C 33rd slice). The receiver is passed separately, so inference
        // looks at the remaining parameters.
        if let Some((_, function)) = self
            .decls
            .generic_methods
            .get(&format!("{symbol_ty}::{method}"))
            .cloned()
        {
            let mut arg_tys = Vec::with_capacity(args.len());
            for arg in args {
                arg_tys.push(self.expr_ty(arg, None));
            }
            let Some(subst) = infer_generic_method_subst(&function, &arg_tys, Some(&ret)) else {
                return Err(Diagnostic::error(
                    "E4008",
                    format!("cannot infer type arguments for generic method `{method}`"),
                    expr.span,
                ));
            };
            let start = usize::from(
                function
                    .params
                    .first()
                    .map(|param| param.name.name == "self")
                    .unwrap_or(false),
            );
            let hints = {
                let saved = std::mem::replace(&mut self.generic_subst, subst.clone());
                let hints = function.params[start..]
                    .iter()
                    .map(|param| {
                        param
                            .ty
                            .as_ref()
                            .and_then(|ty| self.resolve_type_expr(ty).ok())
                    })
                    .collect::<Vec<_>>();
                self.generic_subst = saved;
                hints
            };
            let symbol =
                self.instantiate_generic_method(&symbol_ty, &function, subst, expr.span)?;
            let mut lowered_args = vec![self_arg];
            for (arg, hint) in args.iter().zip(hints.iter()) {
                lowered_args.push(self.lower_expr(arg, hint.as_ref())?);
            }
            let fresh_shells = self.fresh_array_arg_shells(args, &lowered_args[1..]);
            let fresh_maps = self.fresh_map_arg_values(args, &lowered_args[1..]);
            let dst = if matches!(ret, MirTy::Unit) {
                None
            } else {
                Some(self.temp())
            };
            self.emit(MirInstr::Call {
                dst,
                symbol,
                args: lowered_args,
                ret: ret.clone(),
            });
            self.release_arg_shells(fresh_shells);
            self.release_map_args(fresh_maps);
            return Ok(match dst {
                Some(dst) => dst,
                None => self.unit_temp(),
            });
        }
        // Impl-level generic method (`impl<T> Box<T>`): bind the impl
        // parameters from the receiver, infer method parameters from the
        // arguments, then monomorphise (v0.5 M23C 34th slice). A concrete impl
        // (`impl Box<Int>`) for the same receiver type wins.
        let impl_base = base_type_name(&symbol_ty).to_string();
        let has_concrete = self
            .decls
            .methods
            .contains_key(&format!("{symbol_ty}::{method}"));
        if let Some(definition) = (!has_concrete)
            .then(|| {
                self.decls
                    .impl_generic_methods
                    .get(&impl_base)
                    .and_then(|methods| {
                        methods
                            .iter()
                            .find(|def| def.method.name.name == method)
                            .cloned()
                    })
            })
            .flatten()
        {
            // Bind from the resolved MIR receiver type rather than the
            // checker's AST type: a trait default body is checked in trait
            // context, so its receiver is reported as `Generic("Self")`
            // (v0.5 M23C 36th slice).
            let mut subst = HashMap::new();
            if !self.bind_impl_type_mir(
                &definition.self_ty,
                &receiver_ty,
                &definition.impl_generics,
                &mut subst,
            ) {
                return Err(Diagnostic::error(
                    "E4008",
                    format!("cannot infer impl type arguments for method `{method}`"),
                    expr.span,
                ));
            }
            let mut arg_tys = Vec::with_capacity(args.len());
            for arg in args {
                arg_tys.push(self.expr_ty(arg, None));
            }
            // Impl parameters bound by the receiver are passed in as the
            // initial substitution; remaining impl parameters (`U` in
            // `impl<T, U> Trait<U> for Type<T>`) and method parameters are
            // inferred from the call (v0.5 M23C 36th slice).
            let Some(method_subst) = Self::infer_impl_method_subst(
                &definition.method,
                &definition.impl_generics,
                &subst,
                &arg_tys,
                Some(&ret),
            ) else {
                return Err(Diagnostic::error(
                    "E4008",
                    format!("cannot infer type arguments for generic method `{method}`"),
                    expr.span,
                ));
            };
            subst = method_subst;
            let self_name = match &receiver_ty {
                MirTy::Ptr(inner) => match inner.as_ref() {
                    MirTy::Struct(name) | MirTy::Enum(name) => name.clone(),
                    _ => String::new(),
                },
                _ => String::new(),
            };
            if self_name.is_empty() {
                return Err(Diagnostic::error(
                    "E4008",
                    format!("cannot determine the self type for method `{method}`"),
                    expr.span,
                ));
            }
            let start = usize::from(
                definition
                    .method
                    .params
                    .first()
                    .map(|param| param.name.name == "self")
                    .unwrap_or(false),
            );
            let hints = {
                let saved = std::mem::replace(&mut self.generic_subst, subst.clone());
                let hints = definition.method.params[start..]
                    .iter()
                    .map(|param| {
                        param
                            .ty
                            .as_ref()
                            .and_then(|ty| self.resolve_type_expr(ty).ok())
                    })
                    .collect::<Vec<_>>();
                self.generic_subst = saved;
                hints
            };
            let symbol = self.instantiate_impl_generic_method(
                &impl_base,
                &self_name,
                &definition.method,
                &definition.impl_generics,
                subst,
                &definition.trait_subst,
                expr.span,
            )?;
            let mut lowered_args = vec![self_arg];
            for (arg, hint) in args.iter().zip(hints.iter()) {
                lowered_args.push(self.lower_expr(arg, hint.as_ref())?);
            }
            let fresh_shells = self.fresh_array_arg_shells(args, &lowered_args[1..]);
            let fresh_maps = self.fresh_map_arg_values(args, &lowered_args[1..]);
            let dst = if matches!(ret, MirTy::Unit) {
                None
            } else {
                Some(self.temp())
            };
            self.emit(MirInstr::Call {
                dst,
                symbol,
                args: lowered_args,
                ret: ret.clone(),
            });
            self.release_arg_shells(fresh_shells);
            self.release_map_args(fresh_maps);
            return Ok(dst.unwrap_or_else(|| self.unit_temp()));
        }
        let mut lowered_args = vec![self_arg];
        for arg in args {
            lowered_args.push(self.lower_expr(arg, None)?);
        }
        let fresh_shells = self.fresh_array_arg_shells(args, &lowered_args[1..]);
        let fresh_maps = self.fresh_map_arg_values(args, &lowered_args[1..]);
        let symbol = format!("tess_m_{}_{}", sanitize(&symbol_ty), method);
        let dst = if matches!(ret, MirTy::Unit) {
            None
        } else {
            Some(self.temp())
        };
        self.emit(MirInstr::Call {
            dst,
            symbol,
            args: lowered_args,
            ret: ret.clone(),
        });
        self.release_arg_shells(fresh_shells);
        self.release_map_args(fresh_maps);
        Ok(dst.unwrap_or_else(|| {
            let dst = self.temp();
            self.emit(MirInstr::Const {
                dst,
                ty: MirTy::Unit,
                value: Const::Unit,
            });
            dst
        }))
    }

    // -- built-in calls and methods ---------------------------------------

    fn call_value(&mut self, symbol: &str, args: Vec<VReg>, ret: MirTy) -> VReg {
        let dst = self.temp();
        self.emit(MirInstr::Call {
            dst: Some(dst),
            symbol: symbol.to_string(),
            args,
            ret,
        });
        dst
    }

    fn call_void(&mut self, symbol: &str, args: Vec<VReg>) -> VReg {
        self.emit(MirInstr::Call {
            dst: None,
            symbol: symbol.to_string(),
            args,
            ret: MirTy::Unit,
        });
        let dst = self.temp();
        self.emit(MirInstr::Const {
            dst,
            ty: MirTy::Unit,
            value: Const::Unit,
        });
        dst
    }

    // -----------------------------------------------------------------------
    // Map reference counting (v0.5 M23C thirty-seventh slice)
    // -----------------------------------------------------------------------

    /// True when `ty` is the opaque `Map<K, V>` heap pointer.
    fn is_map_value(&self, ty: &MirTy) -> bool {
        map_kv_mir(ty).is_some()
    }

    /// A `Map` value produced by a call owns a fresh reference (`Map::new`,
    /// user functions/static methods returning `Map`, and user instance
    /// methods returning `Map`, whose return path transfers or retains one
    /// reference, v0.5 M23C 80th slice), and so does a fresh temporary
    /// `Option`/`Result` constructor payload extraction whose constructor
    /// transferred or retained one reference (v0.5 M23C 76th slice). A path
    /// read or an `Option`/`Result` payload extraction from a non-fresh
    /// receiver (for example `unwrap` on a local binding) is borrowed.
    fn map_expr_owned(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Call { .. } => true,
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => {
                if args.is_empty()
                    && matches!(method.name.as_str(), "unwrap" | "unwrap_err")
                    && self.is_option_result_expr(receiver)
                {
                    self.fresh_payload_map_owned(expr)
                } else {
                    true
                }
            }
            ExprKind::Paren(inner) => self.map_expr_owned(inner),
            _ => self.fresh_payload_map_owned(expr),
        }
    }

    /// True when `expr` is a fresh temporary `Option`/`Result` constructor
    /// payload extraction (`unwrap`/`unwrap_err` or `?`) yielding an owned
    /// `Map` reference (v0.5 M23C 76th slice). The constructor holds one
    /// reference (transferred or retained); the caller takes over that single
    /// reference instead of adding another retain. The extracted result type
    /// must match the constructor argument type so heterogeneous
    /// `Result` payloads are never misclassified.
    fn fresh_payload_map_owned(&self, expr: &Expr) -> bool {
        let Some(payload) = self.fresh_payload_map_expr(expr) else {
            return false;
        };
        let (Some(ty), Some(payload_ty)) = (
            self.expr_ty(expr, None),
            self.expr_ty(payload, None),
        ) else {
            return false;
        };
        ty == payload_ty && self.is_map_value(&ty)
    }

    /// Whether the expression is statically a `Map` value.
    fn expr_is_map(&self, expr: &Expr) -> bool {
        if let Some(ty) = self.expr_ty(expr, None) {
            if self.is_map_value(&ty) {
                return true;
            }
        }
        self.table
            .get(expr)
            .and_then(|ty| self.mir_ty_from_ty(&ty))
            .map(|ty| self.is_map_value(&ty))
            .unwrap_or(false)
    }

    fn emit_map_retain(&mut self, value: VReg) {
        self.call_void("tess_map_retain", vec![value]);
    }

    /// Retain composite-carried `Map` references before they are stored in an
    /// enum/Option/Result value (M23C 38th slice). Direct `Map` arguments keep
    /// the thirty-seventh-slice behaviour; struct/enum/array arguments retain
    /// their directly carried maps or clone their array shell so the container
    /// never dangles after the source binding is released.
    fn retain_carried_args(&mut self, args: &[Expr], lowered: &mut [VReg]) {
        for (arg, value) in args.iter().zip(lowered.iter_mut()) {
            self.mark_object_arg_escape(arg);
            self.mark_agg_array_escape(arg);
            self.mark_array_escape(arg);
            if let Some(ty) = self.expr_ty(arg, None) {
                let owned = self.value_expr_owned(arg, &ty);
                *value = self.store_carried_value(*value, &ty, owned);
            }
        }
    }

    /// Retain the `Map` leaves reachable from a composite value, cloning an
    /// array shell so the container owns its own buffer reference (M23C
    /// 38th/39th slices). Struct leaves are followed recursively; nested
    /// `Option`/`Result` payloads retain by tag. Returns the value to store
    /// (direct map arrays may be cloned).
    fn borrow_carried_value(&mut self, value: VReg, ty: &MirTy) -> VReg {
        if self.is_map_value(ty) {
            self.emit_map_retain(value);
            return value;
        }
        if self.is_map_array(ty) {
            return self.clone_array_value(value, ty);
        }
        if self.is_array_value(ty) {
            // An array buffer owns one private shell per array element
            // (v0.5 M23C 47th slice); clone a borrowed source shell so the
            // buffer can free it without touching the source binding.
            return self.clone_array_value(value, ty);
        }
        if self.is_agg_array(ty) {
            // A container owns a separate shell; the shared buffer reference
            // keeps the element maps alive while the source binding may be
            // released (M23C 40th slice).
            return self.clone_array_value(value, ty);
        }
        if self.is_struct_value(ty) {
            let leaves = self.struct_map_leaves(ty);
            for leaf in leaves {
                let field = self.emit_leaf_value(value, &leaf);
                match leaf.kind {
                    LeafKind::Map => self.emit_map_retain(field),
                    LeafKind::Array => {
                        // Bump the shared buffer reference count; the cloned
                        // shell itself is intentionally discarded (shells are
                        // leaked by design, see README).
                        self.clone_array_value(field, &leaf.ty);
                    }
                    LeafKind::Enum => {
                        self.emit_enum_carried_dispatch(field, &leaf.ty, true);
                    }
                }
            }
            return value;
        }
        if !self.enum_carried_payloads(ty).is_empty() {
            self.emit_enum_carried_dispatch(value, ty, true);
        }
        value
    }

    /// Whether the source expression transfers (owns) the value being stored,
    /// so the container can take over its carried references. Arrays follow
    /// call/method/literal ownership (M23C 39th slice).
    fn value_expr_owned(&self, expr: &Expr, ty: &MirTy) -> bool {
        if self.is_map_value(ty) {
            self.map_expr_owned(expr)
        } else if self.is_map_array(ty) {
            self.array_expr_owned(expr)
        } else if self.is_nested_array(ty) {
            // A directly constructed array literal, direct call/method result or
            // fresh temporary payload extraction owns its shell and transfers
            // it to a nested container; element reads still alias a source
            // shell and stay cloned (v0.5 M23C 47th/90th slices).
            self.fresh_array_shell_expr(expr)
        } else {
            self.agg_expr_owned(expr)
        }
    }

    /// A `[Map]` value produced by a call/method (for example `slice`) or a
    /// literal owns a fresh shell/buffer reference; a path/field/index read is
    /// borrowed (M23C 39th slice).
    fn array_expr_owned(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Call { .. }
            | ExprKind::Array(_)
            | ExprKind::ArrayRepeat { .. } => true,
            ExprKind::MethodCall { .. } => self.owned_call_array_expr(expr),
            ExprKind::Try(_) => self.owned_try_array_expr(expr),
            ExprKind::Paren(inner) => self.array_expr_owned(inner),
            _ => false,
        }
    }

    /// Ownership of a value stored into an array buffer (v0.5 M23C 47th/90th
    /// slices). An array-valued element transfers when it owns a fresh shell:
    /// directly constructed literal/repeat, direct call/method result or fresh
    /// temporary payload extraction. Element reads and other borrowed sources
    /// are cloned because the buffer frees element shells on release. Other
    /// kinds keep the existing carried-value rule.
    fn element_owned(&self, expr: &Expr, elem: &MirTy) -> bool {
        if array_element_ty(elem).is_some() {
            self.fresh_array_shell_expr(expr)
        } else {
            self.value_expr_owned(expr, elem)
        }
    }

    /// Store a composite value into a container: an owned source transfers
    /// its references; a borrowed source retains/clones them.
    fn store_carried_value(&mut self, value: VReg, ty: &MirTy, owned: bool) -> VReg {
        if owned {
            value
        } else {
            self.borrow_carried_value(value, ty)
        }
    }

    /// True when `name` resolves to a binding declared outside the innermost
    /// enclosing `if`/`while`/`for`/`match` body. Its ownership flag cannot be
    /// tracked path-sensitively across sibling branches (v0.5 M23C 42nd
    /// slice).
    fn binding_is_outer(&self, name: &str) -> bool {
        let Some(&entry) = self.control_depths.last() else {
            return false;
        };
        self.scopes
            .iter()
            .enumerate()
            .rev()
            .find(|(_, scope)| scope.contains_key(name))
            .map(|(depth, _)| depth < entry)
            .unwrap_or(false)
    }

    /// Mark the scope-frame binding for `slot` leak-safe without touching the
    /// variable entry (used when a path-dependent assignment cannot release).
    fn mark_agg_escaped(&mut self, slot: SlotId) {
        for frame in self.scope_frames.iter_mut().rev() {
            if let Some(binding) = frame.aggs.iter_mut().find(|b| b.slot == slot) {
                binding.escaped = true;
                break;
            }
        }
    }

    /// Mark a mutable struct local that escapes into a container or a user call
    /// so its snapshot is not released (leak-safe, never dangling).
    fn mark_struct_escape(&mut self, expr: &Expr) {
        let Some(name) = root_path_name(expr) else {
            return;
        };
        let mut escaped_slot = None;
        for scope in self.scopes.iter_mut().rev() {
            if let Some(info) = scope.get_mut(&name) {
                let tracked = matches!(
                    info.agg,
                    AggKind::Struct(_) | AggKind::Enum
                ) || info.owned_obj;
                if tracked && !info.escaped {
                    info.escaped = true;
                    escaped_slot = Some(info.slot);
                }
                break;
            }
        }
        if let Some(slot) = escaped_slot {
            for frame in self.scope_frames.iter_mut().rev() {
                if let Some(binding) = frame.aggs.iter_mut().find(|b| b.slot == slot) {
                    binding.escaped = true;
                    break;
                }
            }
        }
    }

    /// Escape an object-valued expression handed to a callee, returned as a
    /// receiver alias or stored into a container/aggregate (v0.5 M23C
    /// 59th/60th/62nd/63rd slices). A non-empty field projection of an object
    /// value whose type carries no `Map` only aliases its own nested slot
    /// subtree, so remove just that subtree and still release the root object
    /// and sibling slots. Copy-only field projections (scalars, string
    /// handles, function pointers) copy their value and need no escape. A
    /// `Map`-carrying field projection escapes only the matching `Map`
    /// snapshot leaves under its field path (dropping the nested object slot
    /// subtree for object values); root paths, array field projections and
    /// unresolvable types fall back to the whole-binding escape.
    fn mark_object_arg_escape(&mut self, expr: &Expr) {
        self.mark_string_escape(expr);
        if !self.allocates_string(expr) {
            self.mark_string_escape_aliases(expr);
        }
        let Some((_, path)) = field_path_name(expr) else {
            self.mark_struct_escape(expr);
            return;
        };
        if path.is_empty() {
            self.mark_struct_escape(expr);
            return;
        }
        let ty = self
            .expr_ty(expr, None)
            .or_else(|| self.actual_ty(expr));
        let Some(ty) = ty else {
            self.mark_struct_escape(expr);
            return;
        };
        if matches!(
            ty,
            MirTy::Unit
                | MirTy::Bool
                | MirTy::Char
                | MirTy::I8
                | MirTy::I16
                | MirTy::I32
                | MirTy::I64
                | MirTy::U8
                | MirTy::U16
                | MirTy::U32
                | MirTy::U64
                | MirTy::F32
                | MirTy::F64
                | MirTy::String
                | MirTy::FnPtr(..)
        ) {
            // A copy-only field projection (scalar, string handle or function
            // pointer) aliases no aggregate state of the root; no escape
            // (v0.5 M23C 60th/62nd slices).
            return;
        }
        if self.is_object_value(&ty) && !self.aggregate_carries_map(&ty) {
            self.mark_nested_escape(expr);
            return;
        }
        if self.is_map_value(&ty) || self.aggregate_carries_map(&ty) {
            // A `Map`-carrying field projection only aliases the `Map` snapshot
            // leaves under that field path (and, for an object value, the
            // nested object slot subtree); the root and sibling slots/snapshots
            // still release (v0.5 M23C 63rd slice).
            if self.is_object_value(&ty) {
                self.mark_nested_escape(expr);
            }
            if self.mark_map_snapshot_escape(expr) {
                return;
            }
        }
        self.mark_struct_escape(expr);
    }

    /// Mark the `Map` snapshot leaves under the field path of `expr` leak-safe
    /// (v0.5 M23C 63rd slice). Snapshot names are field-path segments; a
    /// snapshot matches when its path starts with the projection path (so both
    /// a direct `r.m` leaf and a nested object field `r.inner` covering deeper
    /// leaves are handled). Returns `false` when no snapshot matched so the
    /// caller falls back to the whole-binding escape.
    fn mark_map_snapshot_escape(&mut self, expr: &Expr) -> bool {
        let Some((name, path)) = field_path_name(expr) else {
            return false;
        };
        if path.is_empty() {
            return false;
        }
        let Some(slot) = self.lookup_var(&name).map(|info| info.slot) else {
            return false;
        };
        let matches = |names: &[String]| -> bool {
            names.len() >= path.len()
                && names.iter().zip(path.iter()).all(|(a, b)| a == b)
        };
        let mut matched = false;
        for frame in self.scope_frames.iter_mut().rev() {
            if let Some(binding) = frame.aggs.iter_mut().find(|b| b.slot == slot) {
                for snapshot in binding.snapshots.iter_mut() {
                    if matches(&snapshot.names) {
                        snapshot.escaped = true;
                        matched = true;
                    }
                }
                break;
            }
        }
        if let Some(info) = self.lookup_var_mut(&name) {
            if let AggKind::Struct(snapshots) = &mut info.agg {
                for snapshot in snapshots.iter_mut() {
                    if matches(&snapshot.names) {
                        snapshot.escaped = true;
                        matched = true;
                    }
                }
            }
        }
        matched
    }

    /// Mark an owned aggregate-array local as escaped so its element releases
    /// are skipped. Any alias or mutation can share the buffer, so the binding
    /// deliberately leaks rather than risking a dangling release (M23C 40th
    /// slice). Only a direct path names the whole tracked binding; a field or
    /// index read yields an element and does not escape the array.
    fn mark_agg_array_escape(&mut self, expr: &Expr) {
        let Some(name) = direct_path_name(expr) else {
            return;
        };
        let mut candidate = None;
        for scope in self.scopes.iter_mut().rev() {
            if let Some(info) = scope.get_mut(&name) {
                if matches!(info.agg, AggKind::Array) && !info.escaped {
                    candidate = Some((info.slot, info.ty.clone(), info.agg.clone()));
                }
                break;
            }
        }
        let Some((slot, ty, agg)) = candidate else {
            return;
        };
        if !matches!(agg, AggKind::Array) || !self.is_agg_array(&ty) {
            return;
        }
        for scope in self.scopes.iter_mut().rev() {
            if let Some(info) = scope.get_mut(&name) {
                info.escaped = true;
                break;
            }
        }
        for frame in self.scope_frames.iter_mut().rev() {
            if let Some(binding) = frame.aggs.iter_mut().find(|b| b.slot == slot) {
                binding.escaped = true;
                break;
            }
        }
    }

    /// True when `ty` is an array value (`ptr<[T]>` / `ptr<[T; N]>`), not a
    /// reference to one (`ptr<ptr<[T]>>`).
    fn is_array_value(&self, ty: &MirTy) -> bool {
        array_element_ty(ty).is_some()
    }

    /// Whether the binding may drop one buffer reference when its shell is
    /// freed (v0.5 M23C 43rd slice). A plain `[String]` buffer is laid out
    /// with `elem_kind = 1`, so releasing it would release element strings
    /// that were transferred without a retain; keep that buffer (and its
    /// strings) process-lifetime and reclaim only the 16-byte shell.
    fn releases_array_buffer(&self, ty: &MirTy) -> bool {
        !matches!(array_element_ty(ty), Some(MirTy::String))
    }

    /// True when `expr` directly constructs a fresh array literal whose
    /// 16-byte shell the binding can take over without cloning (v0.5 M23C
    /// 43rd slice). Direct call results are handled by
    /// `owned_call_array_expr` / `fresh_array_shell_expr` (67th slice).
    fn fresh_array_expr(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Array(_) | ExprKind::ArrayRepeat { .. } => true,
            ExprKind::Paren(inner) => self.fresh_array_expr(inner),
            _ => false,
        }
    }

    /// True when `expr` is a function or method call yielding a fresh
    /// caller-owned array shell (v0.5 M23C 67th/68th/69th slices). Array value
    /// parameters are cloned by every callee (including lambdas, 68th slice)
    /// and array returns transfer their local shell or copy projections and
    /// payload extractions (65th/66th slices), so direct and indirect call
    /// results own their shell and buffer reference. Zero-argument
    /// `unwrap`/`unwrap_err` calls are owned only for non-`Option`/`Result`
    /// receivers (user methods) or fresh temporary constructors; binding/field/
    /// call receivers keep the conservative cloned path (69th slice).
    fn owned_call_array_expr(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Call { .. } => true,
            ExprKind::MethodCall { method, args, .. } => {
                if args.is_empty()
                    && matches!(method.name.as_str(), "unwrap" | "unwrap_err")
                {
                    self.fresh_payload_extract_owned(expr)
                } else {
                    true
                }
            }
            ExprKind::Paren(inner) => self.owned_call_array_expr(inner),
            _ => false,
        }
    }

    fn fresh_array_shell_expr(&self, expr: &Expr) -> bool {
        self.fresh_array_expr(expr)
            || self.owned_call_array_expr(expr)
            || self.owned_try_array_expr(expr)
    }

    /// True when `expr` yields an owned `String` value: an immutable literal
    /// (whose release is a no-op), a `+` concatenation, a `format(...)` whose
    /// result is freshly allocated, a copy-producing `String` method or
    /// scalar `to_string()` conversion. Borrowed paths, fields and plain
    /// single-hole `format("{}", s)` aliases stay unowned (v0.6.16).
    fn fresh_string_expr(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Str(_) => true,
            ExprKind::Paren(inner) => self.fresh_string_expr(inner),
            ExprKind::Binary {
                op: BinaryOp::Add, ..
            } => self.expr_ty(expr, None) == Some(MirTy::String),
            ExprKind::Call { callee, args } => {
                // Every `String`-returning function hands the caller an owned
                // reference (fresh values transfer, borrowed returns retain at
                // the return, v0.6.18), so a typed direct call is fresh. The
                // single-hole `format("{}", s)` is the exception: it reuses
                // the hole value and stays governed by `format_result_fresh`.
                if let ExprKind::Path(path) = &callee.kind {
                    let is_format = path.segments.len() == 1
                        && path.segments[0].name == "format";
                    if !is_format
                        && self.expr_ty(expr, None) == Some(MirTy::String)
                    {
                        return true;
                    }
                }
                self.fresh_string_call(callee, args)
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => {
                if self.expr_ty(expr, None) != Some(MirTy::String) {
                    return false;
                }
                match method.name.as_str() {
                    "trim" | "to_upper" | "to_lower" if args.is_empty() => {
                        if self.expr_ty(receiver, None) == Some(MirTy::String) {
                            true
                        } else {
                            self.user_method_returns_string(
                                receiver,
                                &method.name,
                            )
                        }
                    }
                    "to_string" if args.is_empty() => {
                        match self.expr_ty(receiver, None) {
                            Some(MirTy::String) => self.fresh_string_expr(receiver),
                            Some(ty) => {
                                ty.is_integer()
                                    || ty.is_float()
                                    || matches!(ty, MirTy::Bool | MirTy::Char)
                            }
                            None => false,
                        }
                    }
                    "unwrap" | "unwrap_err" if args.is_empty() => {
                        self.fresh_string_payload_owned(expr)
                    }
                    _ => self.user_method_returns_string(receiver, &method.name),
                }
            }
            ExprKind::Try(_) => self.fresh_string_payload_owned(expr),
            _ => false,
        }
    }

    /// True when `expr` extracts an owned `String` payload from a fresh
    /// `Option<String>`/`Result<String, _>` carrier (`?` or `unwrap`,
    /// v0.6.18).
    fn fresh_string_payload_owned(&self, expr: &Expr) -> bool {
        if self.expr_ty(expr, None) != Some(MirTy::String) {
            return false;
        }
        match &expr.kind {
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } if args.is_empty() && method.name == "unwrap" => {
                self.fresh_string_carrier_owned(receiver)
            }
            ExprKind::Try(inner) => self.fresh_string_carrier_owned(inner),
            ExprKind::Paren(inner) => {
                self.fresh_string_payload_owned(inner)
            }
            _ => false,
        }
    }

    /// True when `expr` is a temporary fresh `Option<String>`/
    /// `Result<String, _>` value whose enum block is discarded after the
    /// extraction: its success payload is an owned `String` reference
    /// transferred to the extractor (`?`/`unwrap`, v0.6.18). Named carrier
    /// variables stay borrowed here; `match` extraction retains instead.
    fn fresh_string_carrier_owned(&self, expr: &Expr) -> bool {
        let Some(ty) = self.expr_ty(expr, None) else {
            return false;
        };
        if !is_option_result_string_ty(&ty) {
            return false;
        }
        match &expr.kind {
            ExprKind::Paren(inner) => {
                self.fresh_string_carrier_owned(inner)
            }
            _ => self.fresh_object_expr(expr),
        }
    }

    /// True when `expr` is the `Option`/`Result` carrier path/local owned by
    /// this binding (fresh object initializer, v0.6.18).
    fn carrier_path_owned(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Paren(inner) => self.carrier_path_owned(inner),
            ExprKind::Path(path) if path.segments.len() == 1 => self
                .lookup_var(&path.segments[0].name)
                .map(|info| info.owned_obj)
                .unwrap_or(false),
            _ => false,
        }
    }

    /// True when a user `impl` method call yields a `String` (v0.6.18):
    /// every `String`-returning method normalizes its returns to owned
    /// references like free functions.
    fn user_method_returns_string(
        &self,
        receiver: &Expr,
        method: &str,
    ) -> bool {
        if matches!(&receiver.kind, ExprKind::SelfExpr) {
            if let Some(self_type) = &self.self_type {
                if self
                    .decls
                    .method_returns
                    .contains_key(&format!("{self_type}::{method}"))
                {
                    return true;
                }
                let base = base_type_name(self_type);
                if self
                    .decls
                    .method_returns
                    .contains_key(&format!("{base}::{method}"))
                {
                    return true;
                }
            }
        }
        for ty in [
            self.expr_ty(receiver, None),
            self.actual_ty(receiver),
        ]
        .into_iter()
        .flatten()
        {
            let name = render_mir_ty_name(&ty);
            if self
                .decls
                .method_returns
                .contains_key(&format!("{name}::{method}"))
            {
                return true;
            }
            let base = base_type_name(&name);
            if self
                .decls
                .method_returns
                .contains_key(&format!("{base}::{method}"))
            {
                return true;
            }
        }
        false
    }

    /// True when a `String` constructor argument already transfers an owned
    /// reference (`some`/`ok` payload normalization, v0.6.18).
    fn string_arg_owned_transfer(&self, arg: &Expr) -> bool {
        if self.fresh_string_expr(arg) {
            return true;
        }
        let mut path = direct_path_name(arg);
        if path.is_none() {
            if let ExprKind::MethodCall {
                receiver,
                method,
                args,
            } = &arg.kind
            {
                if method.name == "to_string"
                    && args.is_empty()
                    && self.expr_ty(receiver, None) == Some(MirTy::String)
                {
                    path = direct_path_name(receiver);
                }
            }
        }
        if let Some(name) = path {
            if let Some(info) = self.lookup_var(&name) {
                // Moving a named local's reference is only safe in a terminal
                // `return` expression (the function exits afterwards); a
                // non-return constructor retains so later uses of the local
                // cannot dangle when the payload is released (v0.6.18).
                return self.return_escape_depth > 0
                    && info.owned_str
                    && !info.escaped
                    && !self.string_prescan_escaped.contains(&name);
            }
        }
        false
    }

    /// True when a call expression produces a freshly allocated `String`
    /// (v0.6.16). User functions stay conservative; `format`, `std::string::
    /// byte_slice` and `std::json::stringify` allocate a new string.
    fn fresh_string_call(&self, callee: &Expr, args: &[Expr]) -> bool {
        let ExprKind::Path(path) = &callee.kind else {
            return false;
        };
        if path.segments.len() == 1 {
            if path.segments[0].name == "format" {
                return self.format_result_fresh(args);
            }
            return false;
        }
        if path.segments.len() == 2 {
            if let Some(module) = builtin_std_module(&path.segments[0].name) {
                let function = path.segments[1].name.as_str();
                if (module == "string" && function == "byte_slice")
                    || (module == "json" && function == "stringify")
                {
                    return true;
                }
            }
        }
        false
    }

    /// True when `format(...)` produces a freshly allocated string: a
    /// multi-piece template always concatenates, and a single-hole template
    /// reuses the hole value which is owned only when the conversion
    /// allocates or the argument expression is itself fresh (v0.6.16).
    fn format_result_fresh(&self, args: &[Expr]) -> bool {
        let Some(first) = args.first() else {
            return false;
        };
        let ExprKind::Str(template) = &first.kind else {
            return false;
        };
        let parts = parse_format_template(template);
        if parts.len() >= 2 {
            return true;
        }
        let Some(FormatPart::Hole) = parts.first() else {
            return false;
        };
        match args.get(1) {
            Some(argument) => match self.expr_ty(argument, None) {
                Some(MirTy::String) => self.fresh_string_expr(argument),
                Some(_) => true,
                None => false,
            },
            None => false,
        }
    }

    /// True when releasing the `String` value of `expr` is meaningful: an
    /// allocating fresh expression (literals are immortal and skipped to keep
    /// MIR unchanged) (v0.6.16).
    fn allocates_string(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Paren(inner) => self.allocates_string(inner),
            ExprKind::Str(_) => false,
            _ => self.fresh_string_expr(expr),
        }
    }

    /// Collect the caller-owned 16-byte shells created by fresh array
    /// literals or direct call results used as by-value call arguments
    /// (v0.5 M23C 46th/67th slices). The callee clones every array value
    /// parameter in `install_params` (`tess_array_clone`), so the caller's
    /// shell is an independent temporary that can be released once the call
    /// returns.
    fn fresh_array_arg_shells(
        &self,
        args: &[Expr],
        lowered: &[VReg],
    ) -> Vec<(VReg, MirTy)> {
        let mut shells = Vec::new();
        for (arg, value) in args.iter().zip(lowered.iter()) {
            if !self.fresh_array_shell_expr(arg) {
                continue;
            }
            let Some(ty) = self.expr_ty(arg, None) else {
                continue;
            };
            if !self.is_array_value(&ty) {
                continue;
            }
            shells.push((*value, ty));
        }
        shells
    }

    /// Release the argument shells collected by `fresh_array_arg_shells`.
    /// Aggregate arrays walk elements only when their buffer is the last
    /// reference; `[String]` buffers stay process-lifetime, so only the
    /// 16-byte shell is freed.
    fn release_arg_shells(&mut self, shells: Vec<(VReg, MirTy)>) {
        for (value, ty) in shells {
            self.release_array_temp(value, &ty);
        }
    }

    /// Collect caller-owned temporary `Map` argument registers (v0.5 M23C
    /// 77th slice). Like array value parameters, the callee borrows `Map`
    /// value parameters (it retains them when storing or returning them), so
    /// an owned caller temporary can be released once the call returns.
    /// Borrowed sources (paths/fields/index projections or non-fresh method
    /// results) are never released.
    fn fresh_map_arg_values(
        &self,
        args: &[Expr],
        lowered: &[VReg],
    ) -> Vec<VReg> {
        let mut maps = Vec::new();
        for (arg, value) in args.iter().zip(lowered.iter()) {
            if self.expr_is_map(arg) && self.map_expr_owned(arg) {
                maps.push(*value);
            }
        }
        maps
    }

    /// Release the argument `Map` temporaries collected by
    /// `fresh_map_arg_values` once the call has returned.
    fn release_map_args(&mut self, maps: Vec<VReg>) {
        for value in maps {
            self.emit_map_release_value(value);
        }
    }

    /// Whether `get` on a temporary array of type `ty` may release the
    /// receiver after the call (v0.5 M23C 84th/85th/86th/87th/88th/89th slices).
    /// Scalar and `String` elements are read as value copies or string handles
    /// that never alias the memory reclaimed by `release_array_temp`
    /// (`[String]` only frees the 16-byte shell; its buffer and strings stay
    /// process-lifetime). Struct/enum elements without `Map` leaves use buffer
    /// `elem_kind = 0`: releasing the receiver frees only the buffer and the
    /// 16-byte shell and never walks or frees element objects, so the payload
    /// pointer stays valid (85th slice). Direct `Map` elements retain the
    /// extracted map on the hit path before the receiver buffer drops its
    /// element references (86th slice); map-carrying aggregate elements retain
    /// their carried maps/array references on the hit path before the
    /// receiver walks and releases buffer element leaves (87th slice). Nested
    /// array elements clone the extracted inner shell on the hit path before
    /// the receiver buffer frees its element shells and drops their buffer
    /// references (88th slice). `Json` elements are copied opaque handles
    /// whose process-lifetime nodes never alias the receiver buffer or shell,
    /// which uses `elem_kind = 0` and never walks element handles (89th slice).
    fn array_get_release_safe(&self, ty: &MirTy) -> bool {
        let Some(elem) = array_element_ty(ty) else {
            return false;
        };
        if matches!(
            elem,
            MirTy::Unit
                | MirTy::Bool
                | MirTy::Char
                | MirTy::I8
                | MirTy::I16
                | MirTy::I32
                | MirTy::I64
                | MirTy::U8
                | MirTy::U16
                | MirTy::U32
                | MirTy::U64
                | MirTy::F32
                | MirTy::F64
                | MirTy::String
                | MirTy::FnPtr(..)
        ) {
            return true;
        }
        // Direct `Map` elements carry one buffer-owned reference per slot;
        // `get` retains the extracted map before the fresh receiver releases
        // the buffer (v0.5 M23C 86th slice), so the `Option` payload stays
        // valid while the receiver shell and buffer are reclaimed.
        if self.is_map_value(&elem) {
            return true;
        }
        // Map-carrying aggregate elements release their carried `Map`
        // leaves/array references when the fresh receiver walks the buffer;
        // `get` retains the extracted payload's carried values first
        // (v0.5 M23C 87th slice), so the payload stays valid.
        if self.is_object_value(&elem) {
            return true;
        }
        // Nested array elements are buffer-owned 16-byte inner shells that
        // `tess_array_release` frees at last owner; `get` clones the extracted
        // inner shell first (v0.5 M23C 88th slice), so the payload keeps its
        // own shell and shared inner buffer reference.
        if self.is_array_value(&elem) {
            return true;
        }
        // `Json` handles are copied raw pointers to process-lifetime nodes;
        // the receiver buffer keeps `elem_kind = 0`, so releasing the buffer
        // and 16-byte shell never walks or frees element handles and the
        // extracted payload stays valid (v0.5 M23C 89th slice).
        self.is_json_value(&elem)
    }

    /// Release one caller-owned array value (v0.5 M23C 46th slice). Mirrors
    /// the shell branch of `release_agg_binding` for an expression temporary.
    fn release_array_temp(&mut self, value: VReg, ty: &MirTy) {
        if self.is_agg_array(ty) {
            self.emit_agg_array_release(value, ty);
        } else if self.releases_array_buffer(ty) {
            self.call_void("tess_array_release", vec![value]);
        }
        self.call_void("tess_free", vec![value]);
    }

    /// Release one discarded fresh struct/enum constructor temporary (v0.5
    /// M23C 72nd slice). Mirrors an owned local object binding: take over its
    /// carried `Map` references through `setup_agg_binding`, collect its fresh
    /// nested object tree, store the value in a hidden slot and run the normal
    /// object release path (nested children, direct array shells, snapshots
    /// and the block itself).
    fn release_fresh_object_temp(
        &mut self,
        value: VReg,
        ty: &MirTy,
        expr: &Expr,
        span: Span,
    ) {
        let owned = self.value_expr_owned(expr, ty);
        let nested = self.owned_nested_slots(expr, ty);
        let slot = self.alloc_slot(ty.clone(), "discarded_obj".to_string());
        let (stored, agg) = self.setup_agg_binding(ty, value, owned, span);
        let addr = self.emit_stack_addr(slot, ty.clone(), span);
        self.emit(MirInstr::Store {
            ty: ty.clone(),
            ptr: addr,
            value: stored,
        });
        let snapshots = match agg {
            AggKind::Struct(snapshots) => snapshots,
            _ => Vec::new(),
        };
        let binding = AggBinding {
            slot,
            ty: ty.clone(),
            snapshots,
            escaped: false,
            object: true,
            shell: false,
            walk: false,
            nested_slots: nested.slots,
            nested_escaped: false,
        };
        self.release_agg_binding(&binding);
    }

    /// Whether a local array binding owns its 16-byte shell. Non-aggregate
    /// arrays always bind a cloned (or freshly constructed) shell; aggregate
    /// `[Map]` / aggregate arrays clone a borrowed source and take over direct
    /// and indirect call results (67th/68th slices) unchanged. An
    /// `Option`/`Result` payload extraction binding owns either the transferred
    /// payload shell or the cloned shell produced for non-temporary operands
    /// (v0.5 M23C 69th/70th slices).
    fn shell_owned_expr(&self, expr: &Expr, ty: &MirTy, tracked: bool) -> bool {
        if !self.is_array_value(ty) {
            return false;
        }
        if self.payload_extract_array_expr(expr) {
            return true;
        }
        match &expr.kind {
            ExprKind::Call { .. } | ExprKind::MethodCall { .. } => {
                self.owned_call_array_expr(expr)
            }
            // `?` extracts an enum payload alias; only a fresh temporary
            // constructor transfers the payload shell to this binding
            // (v0.5 M23C 69th slice).
            ExprKind::Try(_) => self.owned_try_array_expr(expr),
            // An element read borrows the shell stored in the container; the
            // container (or its buffer) owns it (v0.5 M23C 47th slice).
            ExprKind::Index { .. } | ExprKind::Field { .. } => false,
            ExprKind::Paren(inner) => {
                self.shell_owned_expr(inner, ty, tracked)
            }
            _ => true,
        }
    }

    /// Mark an owned array-shell binding leak-safe when its shell may be kept
    /// by a container or a callee. Only a direct path names the whole
    /// binding; a field or index read yields an element.
    /// Mark an owned `String` binding leak-safe when its value may be kept
    /// by another binding, container or callee (v0.6.16). Only direct path
    /// sources alias an owned local; fresh concatenations and conversions
    /// copy their inputs.
    fn mark_string_escape(&mut self, expr: &Expr) {
        let Some(name) = direct_path_name(expr) else {
            return;
        };
        let in_return = self.return_escape_depth > 0;
        let mut slot = None;
        for scope in self.scopes.iter_mut().rev() {
            if let Some(info) = scope.get_mut(&name) {
                if info.owned_str && !info.escaped {
                    if in_return {
                        // Terminal transfer/alias hand-off: skip releasing
                        // this slot at the current return only (v0.6.18).
                        slot = Some(info.slot);
                    } else {
                        info.escaped = true;
                        slot = Some(info.slot);
                    }
                }
                break;
            }
        }
        if let Some(slot) = slot {
            if in_return {
                if !self.return_skip_slots.contains(&slot) {
                    self.return_skip_slots.push(slot);
                }
                return;
            }
            for frame in self.scope_frames.iter_mut().rev() {
                if let Some(binding) =
                    frame.strings.iter_mut().find(|b| b.slot == slot)
                {
                    binding.escaped = true;
                    break;
                }
            }
        }
    }

    /// Conservatively mark every owned `String` local referenced inside an
    /// aliasing expression leak-safe (v0.6.16). Used for unowned String
    /// results such as `format("{}", s)` or user calls that may hand the
    /// argument back to the caller.
    fn mark_string_escape_aliases(&mut self, expr: &Expr) {
        self.mark_string_escape(expr);
        match &expr.kind {
            ExprKind::Paren(inner)
            | ExprKind::Try(inner)
            | ExprKind::Cast { expr: inner, .. }
            | ExprKind::Unary { operand: inner, .. } => {
                self.mark_string_escape_aliases(inner);
            }
            ExprKind::Binary { left, right, .. } => {
                self.mark_string_escape_aliases(left);
                self.mark_string_escape_aliases(right);
            }
            ExprKind::Call { callee, args } => {
                self.mark_string_escape_aliases(callee);
                for arg in args {
                    self.mark_string_escape_aliases(arg);
                }
            }
            ExprKind::MethodCall {
                receiver, args, ..
            } => {
                self.mark_string_escape_aliases(receiver);
                for arg in args {
                    self.mark_string_escape_aliases(arg);
                }
            }
            ExprKind::Field { receiver, .. } => {
                self.mark_string_escape_aliases(receiver);
            }
            ExprKind::Index { target, index } => {
                self.mark_string_escape_aliases(target);
                self.mark_string_escape_aliases(index);
            }
            ExprKind::Array(elements) => {
                for element in elements {
                    self.mark_string_escape_aliases(element);
                }
            }
            ExprKind::ArrayRepeat { elem, len } => {
                self.mark_string_escape_aliases(elem);
                self.mark_string_escape_aliases(len);
            }
            ExprKind::StructLiteral { fields, .. } => {
                for field in fields {
                    self.mark_string_escape_aliases(&field.value);
                }
            }
            _ => {}
        }
    }

    /// Update the tracked ownership of a reassigned `String` local: a fresh
    /// right-hand side stays owned (with the branch escape flag), a borrowed
    /// alias drops the release registration (v0.6.16).
    fn update_str_binding(
        &mut self,
        slot: SlotId,
        owned: bool,
        escaped: bool,
    ) {
        for frame in self.scope_frames.iter_mut().rev() {
            if let Some(index) =
                frame.strings.iter().position(|b| b.slot == slot)
            {
                if owned {
                    frame.strings[index].escaped = escaped;
                } else {
                    frame.strings.remove(index);
                }
                return;
            }
        }
    }

    fn mark_array_escape(&mut self, expr: &Expr) {
        let Some(name) = direct_path_name(expr) else {
            return;
        };
        let mut slot = None;
        for scope in self.scopes.iter_mut().rev() {
            if let Some(info) = scope.get_mut(&name) {
                if info.owned_shell && !info.escaped {
                    info.escaped = true;
                    slot = Some(info.slot);
                }
                break;
            }
        }
        if let Some(slot) = slot {
            for frame in self.scope_frames.iter_mut().rev() {
                if let Some(binding) = frame.aggs.iter_mut().find(|b| b.slot == slot) {
                    binding.escaped = true;
                    break;
                }
            }
        }
    }

    /// Release one aggregate-array buffer element by element when this binding
    /// is the last owner (M23C 40th slice). Elements whose maps were retained
    /// at construction are released here; the shared buffer keeps the 16-byte
    /// shell untouched for aliases that still point at their own shell copy.
    fn emit_agg_array_release(&mut self, value: VReg, ty: &MirTy) {
        let Some(elem_ty) = array_element_ty(ty) else {
            return;
        };
        let eight = self.temp();
        self.emit(MirInstr::Const {
            dst: eight,
            ty: MirTy::I64,
            value: Const::Int(8),
        });
        let data_ptr = self.temp();
        self.emit(MirInstr::PtrOffset {
            dst: data_ptr,
            ty: MirTy::Ptr(Box::new(MirTy::I64)),
            base: value,
            offset: 8,
        });
        let data = self.temp();
        self.emit(MirInstr::Load {
            dst: data,
            ty: MirTy::I64,
            ptr: data_ptr,
        });
        let zero = self.temp();
        self.emit(MirInstr::Const {
            dst: zero,
            ty: MirTy::I64,
            value: Const::Int(0),
        });
        let is_null = self.temp();
        self.emit(MirInstr::Compare {
            dst: is_null,
            ty: MirTy::I64,
            pred: CmpPred::Eq,
            lhs: data,
            rhs: zero,
        });

        let i_slot = self.alloc_slot(MirTy::I64, "agg_arr_i".to_string());
        let rc_block = self.new_block();
        let init_block = self.new_block();
        let header = self.new_block();
        let body = self.new_block();
        let after = self.new_block();
        let done = self.new_block();
        self.terminate(Terminator::CondBr {
            cond: is_null,
            then_block: done,
            else_block: rc_block,
        });

        // Only the last owner walks the elements; any other shell just drops
        // its buffer reference in `after`.
        self.switch_to(rc_block);
        let rc = self.call_value("tess_array_buf_rc", vec![data], MirTy::I64);
        let one = self.temp();
        self.emit(MirInstr::Const {
            dst: one,
            ty: MirTy::I64,
            value: Const::Int(1),
        });
        let is_last = self.temp();
        self.emit(MirInstr::Compare {
            dst: is_last,
            ty: MirTy::I64,
            pred: CmpPred::Eq,
            lhs: rc,
            rhs: one,
        });
        self.terminate(Terminator::CondBr {
            cond: is_last,
            then_block: init_block,
            else_block: after,
        });

        self.switch_to(init_block);
        let i_addr = self.emit_stack_addr(i_slot, MirTy::I64, Span::default());
        self.emit(MirInstr::Store {
            ty: MirTy::I64,
            ptr: i_addr,
            value: zero,
        });
        self.terminate(Terminator::Goto(header));

        self.switch_to(header);
        let i_addr = self.emit_stack_addr(i_slot, MirTy::I64, Span::default());
        let index = self.temp();
        self.emit(MirInstr::Load {
            dst: index,
            ty: MirTy::I64,
            ptr: i_addr,
        });
        let len = self.temp();
        self.emit(MirInstr::ArrayLen {
            dst: len,
            ty: MirTy::I64,
            array: value,
        });
        let more = self.temp();
        self.emit(MirInstr::Compare {
            dst: more,
            ty: MirTy::I64,
            pred: CmpPred::Lt,
            lhs: index,
            rhs: len,
        });
        self.terminate(Terminator::CondBr {
            cond: more,
            then_block: body,
            else_block: after,
        });

        self.switch_to(body);
        let i_addr = self.emit_stack_addr(i_slot, MirTy::I64, Span::default());
        let index = self.temp();
        self.emit(MirInstr::Load {
            dst: index,
            ty: MirTy::I64,
            ptr: i_addr,
        });
        let stride = self.temp();
        self.emit(MirInstr::Const {
            dst: stride,
            ty: MirTy::I64,
            value: Const::Int(8),
        });
        let offset = self.temp();
        self.emit(MirInstr::Binary {
            dst: offset,
            ty: MirTy::I64,
            op: BinOp::Mul,
            lhs: index,
            rhs: stride,
            checked: false,
        });
        let elem_addr = self.temp();
        self.emit(MirInstr::Binary {
            dst: elem_addr,
            ty: MirTy::I64,
            op: BinOp::Add,
            lhs: data,
            rhs: offset,
            checked: false,
        });
        let elem_ptr = self.temp();
        self.emit(MirInstr::Cast {
            dst: elem_ptr,
            from: MirTy::I64,
            to: MirTy::Ptr(Box::new(elem_ty.clone())),
            kind: CastKind::Bitcast,
            value: elem_addr,
        });
        let elem = self.temp();
        self.emit(MirInstr::Load {
            dst: elem,
            ty: elem_ty.clone(),
            ptr: elem_ptr,
        });
        if self.is_struct_value(&elem_ty) {
            for leaf in self.struct_map_leaves(&elem_ty) {
                let field = self.emit_leaf_value(elem, &leaf);
                match leaf.kind {
                    LeafKind::Map => self.emit_map_release_value(field),
                    LeafKind::Array => self.emit_array_buffer_release(field),
                    LeafKind::Enum => {
                        self.emit_enum_carried_dispatch(field, &leaf.ty, false);
                    }
                }
            }
        } else {
            self.emit_enum_carried_dispatch(elem, &elem_ty, false);
        }
        let i_addr = self.emit_stack_addr(i_slot, MirTy::I64, Span::default());
        let index = self.temp();
        self.emit(MirInstr::Load {
            dst: index,
            ty: MirTy::I64,
            ptr: i_addr,
        });
        let one = self.temp();
        self.emit(MirInstr::Const {
            dst: one,
            ty: MirTy::I64,
            value: Const::Int(1),
        });
        let next = self.temp();
        self.emit(MirInstr::Binary {
            dst: next,
            ty: MirTy::I64,
            op: BinOp::Add,
            lhs: index,
            rhs: one,
            checked: true,
        });
        let i_addr = self.emit_stack_addr(i_slot, MirTy::I64, Span::default());
        self.emit(MirInstr::Store {
            ty: MirTy::I64,
            ptr: i_addr,
            value: next,
        });
        self.terminate(Terminator::Goto(header));

        self.switch_to(after);
        self.call_void("tess_array_release", vec![value]);
        self.terminate(Terminator::Goto(done));
        self.switch_to(done);
    }

    /// Drop one buffer reference for an array shell reached through an
    /// aggregate element without zeroing the shell: aliases may still hold the
    /// same shell object (M23C 40th slice).
    fn emit_array_buffer_release(&mut self, value: VReg) {
        let eight = self.temp();
        self.emit(MirInstr::Const {
            dst: eight,
            ty: MirTy::I64,
            value: Const::Int(8),
        });
        let data_ptr = self.temp();
        self.emit(MirInstr::PtrOffset {
            dst: data_ptr,
            ty: MirTy::Ptr(Box::new(MirTy::I64)),
            base: value,
            offset: 8,
        });
        let data = self.temp();
        self.emit(MirInstr::Load {
            dst: data,
            ty: MirTy::I64,
            ptr: data_ptr,
        });
        let len = self.temp();
        self.emit(MirInstr::ArrayLen {
            dst: len,
            ty: MirTy::I64,
            array: value,
        });
        self.call_void("tess_array_buf_release", vec![data, len]);
    }

    /// True when `ty` is a struct value (not the opaque `Map` struct).
    fn is_struct_value(&self, ty: &MirTy) -> bool {
        let MirTy::Ptr(inner) = ty else {
            return false;
        };
        matches!(inner.as_ref(), MirTy::Struct(_)) && !self.is_map_value(ty)
    }

    /// True when `ty` is a heap-allocated struct or enum object produced by a
    /// constructor (`StructNew`/`EnumNew`). Opaque handle structs (`Map`,
    /// `Json`) are excluded (v0.5 M23C 41st slice).
    fn is_object_value(&self, ty: &MirTy) -> bool {
        let MirTy::Ptr(inner) = ty else {
            return false;
        };
        match inner.as_ref() {
            MirTy::Enum(_) => true,
            MirTy::Struct(name) => name != "Json" && !self.is_map_value(ty),
            _ => false,
        }
    }

    /// True when `ty` is the opaque `std::json` document handle
    /// (`ptr<struct<Json>>`). Nodes and decoded strings are process-lifetime
    /// and the handle is copied by value (v0.5 M23C 89th slice).
    fn is_json_value(&self, ty: &MirTy) -> bool {
        let MirTy::Ptr(inner) = ty else {
            return false;
        };
        matches!(inner.as_ref(), MirTy::Struct(name) if name == "Json")
    }

    /// True when a method call on a receiver whose rendered type name is
    /// `ty_name` resolves to a method proven to return a fresh object (v0.5
    /// M23C 92nd/96th/97th slices). Exact concrete/generic method keys keep
    /// precedence over impl-level generic block methods, which are keyed by
    /// their base type name (`Box::method`, 97th slice).
    fn fresh_method_call_proven(&self, ty_name: &str, method: &str) -> bool {
        let exact = format!("{ty_name}::{method}");
        if self.decls.fresh_methods.contains(&exact) {
            return true;
        }
        if self.decls.methods.contains_key(&exact)
            || self.decls.generic_methods.contains_key(&exact)
        {
            return false;
        }
        let base = base_type_name(ty_name);
        self.decls
            .impl_generic_methods
            .get(base)
            .map(|defs| {
                defs.iter().any(|def| def.method.name.name == method)
            })
            .unwrap_or(false)
            && self.decls.fresh_methods.contains(&format!("{base}::{method}"))
    }

    /// True when `expr` directly constructs a fresh struct/enum object that
    /// the binding can own. Calls/method results are excluded unless proven
    /// fresh (92nd/96th/97th slices, including generic functions, method-level
    /// generic methods and impl-level generic block methods); a fresh
    /// temporary `Option`/`Result` payload extraction yielding a fresh object
    /// is owned from the 94th slice on.
    fn fresh_object_expr(&self, expr: &Expr) -> bool {
        if self.fresh_payload_object_owned(expr) {
            return true;
        }
        match &expr.kind {
            ExprKind::StructLiteral { .. } | ExprKind::None => true,
            ExprKind::Path(path) => {
                if path.segments.len() < 2 {
                    return false;
                }
                let enum_name =
                    path.segments[path.segments.len() - 2].name.clone();
                let variant =
                    path.segments.last().map(|ident| ident.name.clone());
                variant
                    .map(|variant| {
                        self.decls.enum_tag(&enum_name, &variant).is_some()
                    })
                    .unwrap_or(false)
            }
            ExprKind::Call { callee, .. } => {
                let ExprKind::Path(path) = &callee.kind else {
                    return false;
                };
                if path.segments.len() == 1 {
                    let name = path.segments[0].name.as_str();
                    if matches!(name, "some" | "ok" | "err") {
                        return true;
                    }
                    // A declared function (generic or not) proven to always
                    // return a fresh object transfers ownership to the caller
                    // (v0.5 M23C 92nd/96th slices); a local binding shadowing
                    // the name stays borrowed.
                    return self.lookup_var(name).is_none()
                        && self.decls.functions.contains_key(name)
                        && self.decls.fresh_functions.contains(name);
                }
                if path.segments.len() >= 2 {
                    let enum_name =
                        path.segments[path.segments.len() - 2].name.clone();
                    let variant = path
                        .segments
                        .last()
                        .map(|ident| ident.name.clone());
                    if variant
                        .map(|variant| {
                            self.decls.enum_tag(&enum_name, &variant).is_some()
                        })
                        .unwrap_or(false)
                    {
                        return true;
                    }
                    let joined = path
                        .segments
                        .iter()
                        .map(|segment| segment.name.as_str())
                        .collect::<Vec<_>>()
                        .join("::");
                    if self.decls.methods.contains_key(&joined)
                        || self.decls.generic_methods.contains_key(&joined)
                    {
                        return self.decls.fresh_methods.contains(&joined);
                    }
                    let last = path
                        .segments
                        .last()
                        .map(|segment| segment.name.as_str())
                        .unwrap_or_default();
                    let qualifier =
                        path.segments[path.segments.len() - 2].name.as_str();
                    if self
                        .decls
                        .impl_generic_methods
                        .get(qualifier)
                        .map(|defs| {
                            defs.iter().any(|def| {
                                def.method.name.name == last
                            })
                        })
                        .unwrap_or(false)
                    {
                        return self
                            .decls
                            .fresh_methods
                            .contains(&format!("{qualifier}::{last}"));
                    }
                    return self.lookup_var(last).is_none()
                        && self.decls.functions.contains_key(last)
                        && self.decls.fresh_functions.contains(last);
                }
                false
            }
            ExprKind::MethodCall {
                receiver, method, ..
            } => {
                // A user method proven to always return a fresh object hands
                // ownership to the caller (v0.5 M23C 92nd/96th/97th slices);
                // built-in and unproven methods stay leak-safe.
                if let Some(ty) = self.expr_ty(receiver, None) {
                    let symbol_ty = render_mir_ty_name(&ty);
                    if self.fresh_method_call_proven(&symbol_ty, &method.name) {
                        return true;
                    }
                }
                if matches!(&receiver.kind, ExprKind::SelfExpr) {
                    if let Some(self_type) = &self.self_type {
                        if self.fresh_method_call_proven(self_type, &method.name)
                        {
                            return true;
                        }
                    }
                }
                false
            }
            ExprKind::Paren(inner) => self.fresh_object_expr(inner),
            _ => false,
        }
    }

    /// Recursively collect `Map` leaves reachable through a struct's fields:
    /// nested structs are followed, `[Map]` fields and enum/`Option`/`Result`
    /// fields carrying maps become leaves (M23C 39th slice). Recursive type
    /// cycles and nesting beyond [`Self::MAX_MAP_LEAF_DEPTH`] stop expanding so
    /// the traversal always terminates; those deeper maps stay leaked.
    fn struct_map_leaves(&self, ty: &MirTy) -> Vec<MapLeaf> {
        if !self.is_struct_value(ty) {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut names = Vec::new();
        let mut steps = Vec::new();
        let mut visiting = Vec::new();
        self.collect_struct_map_leaves(ty, &mut names, &mut steps, &mut out, &mut visiting, 0);
        out
    }

    const MAX_MAP_LEAF_DEPTH: usize = 8;

    /// Direct array-valued fields of a struct value as `(offset, field type)`
    /// in declaration order (v0.5 M23C 48th slice). Nested structs are not
    /// traversed: nested object blocks stay process-lifetime, so reclaiming a
    /// shared nested field could double free. Direct `[Map]` fields are left to
    /// the map snapshot path, which already owns their buffer reference.
    fn struct_array_fields(&self, ty: &MirTy) -> Vec<(i64, MirTy)> {
        let MirTy::Ptr(inner) = ty else {
            return Vec::new();
        };
        let MirTy::Struct(name) = inner.as_ref() else {
            return Vec::new();
        };
        if name == "Json" || self.is_map_value(ty) {
            return Vec::new();
        }
        let Some(definition) = self.decls.struct_def(name) else {
            return Vec::new();
        };
        let subst = self.field_subst_name(name);
        let mut out = Vec::new();
        for (index, (_, field_ty, _)) in definition.fields.iter().enumerate() {
            let Ok(field_ty) = self.resolve_type_expr_subst(field_ty, &subst)
            else {
                continue;
            };
            if self.is_array_value(&field_ty) && !self.is_map_array(&field_ty) {
                out.push(((index as i64) * 8, field_ty));
            }
        }
        out
    }

    /// Nested object slots owned by a binding initialized from a fresh
    /// constructor at any depth (v0.5 M23C 49th/50th/51st slices). Only
    /// initializers that are themselves fresh constructors transfer ownership;
    /// borrowed sources and call results stay shared/leaked. Each struct root
    /// records every object-valued field written by a fresh constructor, each
    /// enum root records every fresh object payload, and the same rules apply
    /// recursively to every recorded slot. Slots are flattened with parent
    /// indices (`-1` for the binding root), parents always before children.
    fn owned_nested_slots(&self, expr: &Expr, ty: &MirTy) -> OwnedNested {
        let mut out = OwnedNested::default();
        self.collect_owned_nested(expr, ty, -1, &mut out.slots);
        out
    }

    fn collect_owned_nested(
        &self,
        expr: &Expr,
        ty: &MirTy,
        parent: i32,
        out: &mut Vec<OwnedNestedSlot>,
    ) {
        // A fresh payload extraction owns the payload object itself; register
        // the nested object slots inside that payload under the same parent
        // (v0.5 M23C 94th slice).
        if self.fresh_payload_object_owned(expr) {
            if let Some(payload) = self.fresh_payload_object_expr(expr) {
                self.collect_owned_nested(payload, ty, parent, out);
                return;
            }
        }
        match &expr.kind {
            ExprKind::Paren(inner) => {
                self.collect_owned_nested(inner, ty, parent, out);
            }
            ExprKind::StructLiteral { ty: path, fields } => {
                if !self.is_struct_value(ty) {
                    return;
                }
                let Some(name) = path.segments.last().map(|ident| ident.name.clone()) else {
                    return;
                };
                let Some(definition) = self.decls.struct_def(&name) else {
                    return;
                };
                // Use the canonical `Name<args>` from the MIR type so generic
                // field types substitute like `lower_struct_literal`.
                let canonical = match ty {
                    MirTy::Ptr(inner) => match inner.as_ref() {
                        MirTy::Struct(name) => Some(name.clone()),
                        _ => None,
                    },
                    _ => None,
                };
                let subst = match canonical {
                    Some(name) => self.field_subst_name(&name),
                    None => self.field_subst(self.table.get(expr)),
                };
                for (index, (field_name, field_ty, default)) in
                    definition.fields.iter().enumerate()
                {
                    let Ok(field_ty) = self.resolve_type_expr_subst(field_ty, &subst)
                    else {
                        continue;
                    };
                    if !self.is_object_value(&field_ty) {
                        continue;
                    }
                    let init = fields
                        .iter()
                        .find(|init| &init.name.name == field_name)
                        .map(|init| &init.value)
                        .or(default.as_ref());
                    let Some(init) = init else {
                        continue;
                    };
                    if self.fresh_object_expr(init) {
                        let slot_index = out.len() as i32;
                        out.push(OwnedNestedSlot {
                            parent,
                            offset: (index as i64) * 8,
                            index: 0,
                            ty: field_ty.clone(),
                        });
                        self.collect_owned_nested(
                            init,
                            &field_ty,
                            slot_index,
                            out,
                        );
                    }
                }
            }
            ExprKind::Call { callee, args } => {
                let ExprKind::Path(path) = &callee.kind else {
                    return;
                };
                let tag = if path.segments.len() == 1 {
                    match path.segments[0].name.as_str() {
                        "some" | "ok" => 0,
                        "err" => 1,
                        _ => return,
                    }
                } else {
                    let enum_name =
                        path.segments[path.segments.len() - 2].name.clone();
                    let variant = path
                        .segments
                        .last()
                        .map(|ident| ident.name.clone())
                        .unwrap_or_default();
                    let Some(tag) = self.decls.enum_tag(&enum_name, &variant)
                    else {
                        return;
                    };
                    tag
                };
                for (index, arg) in args.iter().enumerate() {
                    if !self.fresh_object_expr(arg) {
                        continue;
                    }
                    let Some(arg_ty) = self.expr_ty(arg, None) else {
                        continue;
                    };
                    if self.is_object_value(&arg_ty) {
                        let slot_index = out.len() as i32;
                        out.push(OwnedNestedSlot {
                            parent,
                            offset: tag as i64,
                            index: index as u32,
                            ty: arg_ty.clone(),
                        });
                        self.collect_owned_nested(
                            arg,
                            &arg_ty,
                            slot_index,
                            out,
                        );
                    }
                }
            }
            _ => {}
        }
    }

    /// Mark the binding rooted at `expr` leak-safe for nested object shells
    /// (v0.5 M23C 49th/55th slices). A field path removes only its target slot
    /// subtree from the ownership ledger so sibling subtrees still release;
    /// the whole binding (root path, index place, ...) keeps the legacy
    /// whole-tree escape.
    fn mark_nested_escape(&mut self, expr: &Expr) {
        if self.suppress_nested_escape {
            return;
        }
        let Some((name, path)) = field_path_name(expr) else {
            let Some(name) = root_path_name(expr) else {
                return;
            };
            self.mark_nested_escape_whole(&name);
            return;
        };
        if path.is_empty() {
            self.mark_nested_escape_whole(&name);
            return;
        }
        if !self.drop_nested_slot_path(&name, &path) {
            self.mark_nested_escape_whole(&name);
        }
    }

    /// Mark the entire nested-object ledger of `name` leak-safe (v0.5 M23C
    /// 49th/55th slices).
    fn mark_nested_escape_whole(&mut self, name: &str) {
        let Some(info) = self.lookup_var(name) else {
            return;
        };
        if !info.nested_owned {
            return;
        }
        let slot = info.slot;
        for frame in self.scope_frames.iter_mut().rev() {
            if let Some(binding) = frame.aggs.iter_mut().find(|b| b.slot == slot)
            {
                binding.nested_escaped = true;
                return;
            }
        }
    }

    /// Remove the owned nested slot subtree at the field path `path` of local
    /// `name` from the binding's ledger so the aliased subtree leaks safely
    /// while sibling slots still release (v0.5 M23C 55th slice). Returns
    /// `false` only when the variable is not tracked, so the caller can fall
    /// back conservatively; a path with no owned slot is a leak-safe no-op.
    fn drop_nested_slot_path(&mut self, name: &str, path: &[String]) -> bool {
        let Some(info) = self.lookup_var(name) else {
            return false;
        };
        if !info.nested_owned {
            return true;
        }
        let info_ty = info.ty.clone();
        let root_slot = info.slot;
        let Some((old_slots, nested_escaped, _)) =
            self.agg_binding_state(root_slot)
        else {
            return true;
        };
        if nested_escaped || old_slots.is_empty() {
            return true;
        }
        let mut cur_ty = info_ty;
        let mut steps: Vec<i64> = Vec::with_capacity(path.len());
        for segment in path {
            if !self.is_struct_value(&cur_ty) {
                return true;
            }
            let MirTy::Ptr(inner) = &cur_ty else {
                return true;
            };
            let MirTy::Struct(type_name) = inner.as_ref() else {
                return true;
            };
            let type_name = type_name.clone();
            let Some(offset) = self.decls.field_offset(&type_name, segment)
            else {
                return true;
            };
            steps.push(offset);
            let subst = self.field_subst_name(&type_name);
            let Some(field_expr) = self.decls.field_type(&type_name, segment)
            else {
                return true;
            };
            let Ok(step_ty) =
                self.resolve_type_expr_subst(field_expr, &subst)
            else {
                return true;
            };
            cur_ty = step_ty;
        }
        let mut parent_slot: i32 = -1;
        let mut target: Option<usize> = None;
        for offset in steps {
            let Some(index) = old_slots.iter().position(|slot| {
                slot.parent == parent_slot
                    && slot.offset == offset
                    && slot.index == 0
            }) else {
                // No ledger entry at this path: nothing would be released.
                return true;
            };
            target = Some(index);
            parent_slot = index as i32;
        }
        let Some(target) = target else {
            return true;
        };
        self.remove_nested_slot_targets(name, root_slot, &old_slots, &[target]);
        true
    }

    /// Remove the union of `targets` and all their descendants from the
    /// nested-object ledger of `name`, remapping kept parent indices (v0.5
    /// M23C 55th/56th slices).
    fn remove_nested_slot_targets(
        &mut self,
        name: &str,
        root_slot: SlotId,
        old_slots: &[OwnedNestedSlot],
        targets: &[usize],
    ) {
        let mut removed = vec![false; old_slots.len()];
        for &target in targets {
            if let Some(flag) = removed.get_mut(target) {
                *flag = true;
            }
        }
        for (index, slot) in old_slots.iter().enumerate() {
            let parent = slot.parent;
            if parent >= 0 && removed[parent as usize] {
                removed[index] = true;
            }
        }
        let mut remap = vec![-1i32; old_slots.len()];
        let mut next_slots = Vec::new();
        for (index, slot) in old_slots.iter().enumerate() {
            if removed[index] {
                continue;
            }
            let mut kept = slot.clone();
            if kept.parent >= 0 {
                kept.parent = remap[kept.parent as usize];
            }
            remap[index] = next_slots.len() as i32;
            next_slots.push(kept);
        }
        if let Some(info) = self.lookup_var_mut(name) {
            info.nested_owned = !next_slots.is_empty();
        }
        for frame in self.scope_frames.iter_mut().rev() {
            if let Some(binding) =
                frame.aggs.iter_mut().find(|binding| binding.slot == root_slot)
            {
                binding.nested_slots = next_slots;
                return;
            }
        }
    }

    /// Mark the nested-object slots that enum `match` payload bindings may
    /// alias leak-safe (v0.5 M23C 56th slice). Only payload slots bound by
    /// some arm pattern (including nested pattern chains) are dropped; unbound
    /// sibling payloads and ordinary field slots still release. Falls back to
    /// `mark_nested_escape` for non-place scrutinees, non-enum base types and
    /// patterns whose types cannot be resolved.
    fn mark_match_nested_escape(
        &mut self,
        scrutinee_expr: &Expr,
        scrutinee_ast_ty: Option<&Ty>,
        arms: &[MatchArm],
    ) {
        if self.suppress_nested_escape {
            return;
        }
        let Some((name, path)) = field_path_name(scrutinee_expr) else {
            self.mark_nested_escape(scrutinee_expr);
            return;
        };
        let Some(info) = self.lookup_var(&name) else {
            return;
        };
        if !info.nested_owned {
            return;
        }
        let info_ty = info.ty.clone();
        let root_slot = info.slot;
        let Some((old_slots, nested_escaped, _)) =
            self.agg_binding_state(root_slot)
        else {
            return;
        };
        if nested_escaped || old_slots.is_empty() {
            return;
        }
        let mut base_parent: i32 = -1;
        let mut base_ty = info_ty;
        if !path.is_empty() {
            let mut cur_ty = base_ty.clone();
            let mut steps: Vec<i64> = Vec::with_capacity(path.len());
            for segment in &path {
                if !self.is_struct_value(&cur_ty) {
                    self.mark_nested_escape(scrutinee_expr);
                    return;
                }
                let MirTy::Ptr(inner) = &cur_ty else {
                    self.mark_nested_escape(scrutinee_expr);
                    return;
                };
                let MirTy::Struct(type_name) = inner.as_ref() else {
                    self.mark_nested_escape(scrutinee_expr);
                    return;
                };
                let type_name = type_name.clone();
                let Some(offset) = self.decls.field_offset(&type_name, segment)
                else {
                    self.mark_nested_escape(scrutinee_expr);
                    return;
                };
                steps.push(offset);
                let subst = self.field_subst_name(&type_name);
                let Some(field_expr) = self.decls.field_type(&type_name, segment)
                else {
                    self.mark_nested_escape(scrutinee_expr);
                    return;
                };
                let Ok(step_ty) =
                    self.resolve_type_expr_subst(field_expr, &subst)
                else {
                    self.mark_nested_escape(scrutinee_expr);
                    return;
                };
                cur_ty = step_ty;
            }
            let mut parent_slot: i32 = -1;
            let mut found: Option<usize> = None;
            for offset in steps {
                let Some(index) = old_slots.iter().position(|slot| {
                    slot.parent == parent_slot
                        && slot.offset == offset
                        && slot.index == 0
                }) else {
                    return;
                };
                found = Some(index);
                parent_slot = index as i32;
            }
            let Some(index) = found else {
                return;
            };
            base_parent = index as i32;
            base_ty = cur_ty;
        }
        let MirTy::Ptr(inner) = &base_ty else {
            self.mark_nested_escape(scrutinee_expr);
            return;
        };
        let MirTy::Enum(enum_name) = inner.as_ref() else {
            self.mark_nested_escape(scrutinee_expr);
            return;
        };
        let enum_name = enum_name.clone();
        let mut targets: Vec<usize> = Vec::new();
        for arm in arms {
            let Some(pattern) = &arm.pattern else {
                continue;
            };
            if !self.collect_match_pattern_targets(
                pattern,
                &enum_name,
                scrutinee_ast_ty,
                base_parent,
                &old_slots,
                &mut targets,
            ) {
                self.mark_nested_escape(scrutinee_expr);
                return;
            }
        }
        if targets.is_empty() {
            return;
        }
        self.remove_nested_slot_targets(&name, root_slot, &old_slots, &targets);
    }

    /// Mark the nested-object slot extracted from an `Option`/`Result` place
    /// (`?`, `unwrap`, `unwrap_err`) leak-safe (v0.5 M23C 58th slice). Only
    /// the payload slot `(parent, tag, payload_index)` and its descendants
    /// leave the ledger; the enum block itself and sibling slots still
    /// release. Returns `false` when the place or its types cannot be
    /// resolved so the caller can fall back conservatively.
    fn mark_nested_payload_escape(
        &mut self,
        expr: &Expr,
        tag: u32,
        payload_index: u32,
    ) -> bool {
        let Some((name, path)) = field_path_name(expr) else {
            return false;
        };
        let Some(info) = self.lookup_var(&name) else {
            return false;
        };
        if !info.nested_owned {
            return true;
        }
        let info_ty = info.ty.clone();
        let root_slot = info.slot;
        let Some((old_slots, nested_escaped, _)) =
            self.agg_binding_state(root_slot)
        else {
            return true;
        };
        if nested_escaped || old_slots.is_empty() {
            return true;
        }
        let mut base_parent: i32 = -1;
        let mut base_ty = info_ty;
        if !path.is_empty() {
            let mut cur_ty = base_ty.clone();
            let mut steps: Vec<i64> = Vec::with_capacity(path.len());
            for segment in &path {
                if !self.is_struct_value(&cur_ty) {
                    return false;
                }
                let MirTy::Ptr(inner) = &cur_ty else {
                    return false;
                };
                let MirTy::Struct(type_name) = inner.as_ref() else {
                    return false;
                };
                let type_name = type_name.clone();
                let Some(offset) = self.decls.field_offset(&type_name, segment)
                else {
                    return false;
                };
                steps.push(offset);
                let subst = self.field_subst_name(&type_name);
                let Some(field_expr) = self.decls.field_type(&type_name, segment)
                else {
                    return false;
                };
                let Ok(step_ty) =
                    self.resolve_type_expr_subst(field_expr, &subst)
                else {
                    return false;
                };
                cur_ty = step_ty;
            }
            let mut parent_slot: i32 = -1;
            let mut found: Option<usize> = None;
            for offset in steps {
                let Some(index) = old_slots.iter().position(|slot| {
                    slot.parent == parent_slot
                        && slot.offset == offset
                        && slot.index == 0
                }) else {
                    // No ledger entry at this path: nothing owned can leak.
                    return true;
                };
                found = Some(index);
                parent_slot = index as i32;
            }
            let Some(index) = found else {
                return true;
            };
            base_parent = index as i32;
            base_ty = cur_ty;
        }
        if option_result_enum_base(&base_ty).is_none() {
            return false;
        }
        let Some(target) = old_slots.iter().position(|slot| {
            slot.parent == base_parent
                && slot.offset == tag as i64
                && slot.index == payload_index
        }) else {
            return true;
        };
        self.remove_nested_slot_targets(&name, root_slot, &old_slots, &[target]);
        true
    }

    /// Collect nested-object slot targets bound by one match pattern (v0.5
    /// M23C 56th slice). Returns `false` when the pattern or payload types
    /// cannot be resolved so the caller falls back conservatively.
    fn collect_match_pattern_targets(
        &self,
        pattern: &Pattern,
        enum_name: &str,
        scrutinee_ast_ty: Option<&Ty>,
        parent_slot: i32,
        old_slots: &[OwnedNestedSlot],
        targets: &mut Vec<usize>,
    ) -> bool {
        match &pattern.kind {
            PatternKind::Wildcard
            | PatternKind::None
            | PatternKind::Literal(_) => true,
            PatternKind::Error => false,
            PatternKind::Variant { name, args } => {
                let Some(tag) = self.decls.enum_tag(enum_name, &name.name)
                else {
                    return false;
                };
                let Some(arg_patterns) = args else {
                    return true;
                };
                let Some(payload_types) = self.variant_payload_types(
                    enum_name,
                    &name.name,
                    scrutinee_ast_ty,
                ) else {
                    return false;
                };
                if payload_types.len() != arg_patterns.len() {
                    return false;
                }
                for (index, arg) in arg_patterns.iter().enumerate() {
                    let slot_index = old_slots.iter().position(|slot| {
                        slot.parent == parent_slot
                            && slot.offset == tag as i64
                            && slot.index == index as u32
                    });
                    if self.pattern_is_nested(arg, &payload_types[index]) {
                        let MirTy::Ptr(inner) = &payload_types[index] else {
                            return false;
                        };
                        let MirTy::Enum(inner_name) = inner.as_ref() else {
                            return false;
                        };
                        let inner_name = inner_name.clone();
                        if let Some(slot_index) = slot_index {
                            if !self.collect_match_pattern_targets(
                                arg,
                                &inner_name,
                                None,
                                slot_index as i32,
                                old_slots,
                                targets,
                            ) {
                                return false;
                            }
                        }
                    } else {
                        match &arg.kind {
                            PatternKind::Variant { args: None, .. } => {
                                if let Some(slot_index) = slot_index {
                                    targets.push(slot_index);
                                }
                            }
                            PatternKind::Wildcard => {}
                            _ => return false,
                        }
                    }
                }
                true
            }
        }
    }

    /// Release the nested object slots directly below `parent`: struct parents
    /// iterate fields in declaration order, enum parents group payload slots
    /// by tag in first-seen order (v0.5 M23C 49th/50th/51st slices).
    fn emit_nested_children_release(
        &mut self,
        value: VReg,
        ty: &MirTy,
        parent: i32,
        slots: &[OwnedNestedSlot],
    ) {
        if self.is_struct_value(ty) {
            for (slot_index, slot) in slots.iter().enumerate() {
                if slot.parent != parent {
                    continue;
                }
                let field = self.temp();
                self.emit(MirInstr::FieldGet {
                    dst: field,
                    ty: slot.ty.clone(),
                    base: value,
                    offset: slot.offset,
                });
                self.release_nested_object(
                    field,
                    &slot.ty,
                    slot_index as i32,
                    slots,
                );
            }
            return;
        }
        if !matches!(
            ty,
            MirTy::Ptr(inner) if matches!(inner.as_ref(), MirTy::Enum(_))
        ) {
            return;
        }
        let mut tags: Vec<(u32, Vec<(usize, u32)>)> = Vec::new();
        for (slot_index, slot) in slots.iter().enumerate() {
            if slot.parent != parent {
                continue;
            }
            let tag = slot.offset as u32;
            match tags.iter_mut().find(|(seen, _)| *seen == tag) {
                Some((_, group)) => group.push((slot_index, slot.index)),
                None => tags.push((tag, vec![(slot_index, slot.index)])),
            }
        }
        if tags.is_empty() {
            return;
        }
        let tag_value = self.temp();
        self.emit(MirInstr::EnumTag {
            dst: tag_value,
            ty: MirTy::I64,
            value,
        });
        let done = self.new_block();
        let variant_count = tags.len();
        for (index, (variant_tag, group)) in tags.into_iter().enumerate() {
            let case = self.new_block();
            let next = if index + 1 == variant_count {
                done
            } else {
                self.new_block()
            };
            let expected = self.temp();
            self.emit(MirInstr::Const {
                dst: expected,
                ty: MirTy::I64,
                value: Const::Int(variant_tag as i64),
            });
            let cond = self.temp();
            self.emit(MirInstr::Compare {
                dst: cond,
                ty: MirTy::I64,
                pred: CmpPred::Eq,
                lhs: tag_value,
                rhs: expected,
            });
            self.terminate(Terminator::CondBr {
                cond,
                then_block: case,
                else_block: next,
            });
            self.switch_to(case);
            for (slot_index, payload_index) in group {
                let payload_ty = slots[slot_index].ty.clone();
                let payload = self.temp();
                self.emit(MirInstr::EnumPayload {
                    dst: payload,
                    ty: payload_ty.clone(),
                    value,
                    index: payload_index,
                });
                self.release_nested_object(
                    payload,
                    &payload_ty,
                    slot_index as i32,
                    slots,
                );
            }
            self.terminate(Terminator::Goto(done));
            self.switch_to(next);
        }
        self.switch_to(done);
    }

    /// Free one nested object block (v0.5 M23C 49th/50th/51st slices): release
    /// its own nested children first (post-order), then its direct array
    /// shells, then the block itself. The root binding owns these blocks
    /// because their initializers are fresh constructors; `[Map]` buffers
    /// remain owned by their snapshots.
    fn release_nested_object(
        &mut self,
        value: VReg,
        ty: &MirTy,
        slot_index: i32,
        slots: &[OwnedNestedSlot],
    ) {
        self.emit_nested_children_release(value, ty, slot_index, slots);
        if self.is_struct_value(ty) {
            for (offset, field_ty) in self.struct_array_fields(ty) {
                let field = self.temp();
                self.emit(MirInstr::FieldGet {
                    dst: field,
                    ty: field_ty.clone(),
                    base: value,
                    offset,
                });
                self.emit_array_shell_release(field, &field_ty);
            }
        } else if matches!(
            ty,
            MirTy::Ptr(inner) if matches!(inner.as_ref(), MirTy::Enum(_))
        ) {
            self.emit_enum_array_release(value, ty);
        }
        self.call_void("tess_free", vec![value]);
    }

    fn collect_struct_map_leaves(
        &self,
        ty: &MirTy,
        names: &mut Vec<String>,
        steps: &mut Vec<(i64, MirTy)>,
        out: &mut Vec<MapLeaf>,
        visiting: &mut Vec<String>,
        depth: usize,
    ) {
        if depth > Self::MAX_MAP_LEAF_DEPTH {
            return;
        }
        if self.is_map_value(ty) {
            out.push(MapLeaf {
                names: names.clone(),
                steps: steps.clone(),
                kind: LeafKind::Map,
                ty: ty.clone(),
            });
            return;
        }
        if self.is_map_array(ty) {
            out.push(MapLeaf {
                names: names.clone(),
                steps: steps.clone(),
                kind: LeafKind::Array,
                ty: ty.clone(),
            });
            return;
        }
        let MirTy::Ptr(inner) = ty else {
            return;
        };
        if let MirTy::Enum(_) = inner.as_ref() {
            if !self.enum_carried_payloads(ty).is_empty() {
                out.push(MapLeaf {
                    names: names.clone(),
                    steps: steps.clone(),
                    kind: LeafKind::Enum,
                    ty: ty.clone(),
                });
            }
            return;
        }
        let MirTy::Struct(name) = inner.as_ref() else {
            return;
        };
        if visiting.iter().any(|seen| seen == name) {
            return;
        }
        let Some(definition) = self.decls.struct_def(name) else {
            return;
        };
        let subst = self.field_subst_name(name);
        visiting.push(name.clone());
        for (field_name, field_ty, _) in &definition.fields {
            let Ok(field_ty) = self.resolve_type_expr_subst(field_ty, &subst) else {
                continue;
            };
            let Some(offset) = self.decls.field_offset(name, field_name) else {
                continue;
            };
            names.push(field_name.clone());
            steps.push((offset, field_ty.clone()));
            self.collect_struct_map_leaves(
                &field_ty,
                names,
                steps,
                out,
                visiting,
                depth + 1,
            );
            steps.pop();
            names.pop();
        }
        visiting.pop();
    }

    /// Enum/`Option`/`Result` variants whose payloads carry a map, in
    /// declaration order as `(tag, [(payload index, spec)])`. Nested
    /// enum/`Option`/`Result` payloads are kept as [`EnumPayloadSpec::Enum`]
    /// so retain/release recurse by tag; struct payloads are not traversed
    /// (mutable aliasing would be unsafe) and stay leaked (M23C 39th slice).
    fn enum_carried_payloads(
        &self,
        ty: &MirTy,
    ) -> Vec<(u32, Vec<(u32, EnumPayloadSpec)>)> {
        let mut visiting = Vec::new();
        self.enum_carried_payloads_inner(ty, &mut visiting, 0)
    }

    fn enum_carried_payloads_inner(
        &self,
        ty: &MirTy,
        visiting: &mut Vec<String>,
        depth: usize,
    ) -> Vec<(u32, Vec<(u32, EnumPayloadSpec)>)> {
        if depth > Self::MAX_MAP_LEAF_DEPTH {
            return Vec::new();
        }
        let MirTy::Ptr(inner) = ty else {
            return Vec::new();
        };
        let MirTy::Enum(name) = inner.as_ref() else {
            return Vec::new();
        };
        if visiting.iter().any(|seen| seen == name) {
            return Vec::new();
        }
        visiting.push(name.clone());
        let base = base_type_name(name);
        if base == "Option" || base == "Result" {
            let args = canonical_type_args(name).unwrap_or_default();
            let payloads: Vec<(u32, MirTy)> = if base == "Option" {
                args.first()
                    .map(|payload| vec![(0, payload.clone())])
                    .unwrap_or_default()
            } else {
                let mut payloads = Vec::new();
                if let Some(payload) = args.first() {
                    payloads.push((0, payload.clone()));
                }
                if let Some(payload) = args.get(1) {
                    payloads.push((1, payload.clone()));
                }
                payloads
            };
            let mut variants = Vec::new();
            for (tag, payload) in payloads {
                if let Some(spec) =
                    self.enum_payload_spec(&payload, visiting, depth + 1)
                {
                    variants.push((tag, vec![(0, spec)]));
                }
            }
            visiting.pop();
            return variants;
        }
        let Some(definition) = self.decls.enums.get(base) else {
            visiting.pop();
            return Vec::new();
        };
        let mut subst = self.generic_subst.clone();
        if let Some(args) = canonical_type_args(name) {
            for (generic, arg) in definition.generics.iter().zip(args) {
                subst.insert(generic.clone(), arg);
            }
        }
        let mut variants = Vec::new();
        for (tag, (_, payload)) in definition.variants.iter().enumerate() {
            let mut specs = Vec::new();
            for (index, payload_ty) in payload.iter().enumerate() {
                let Ok(payload_ty) = self.resolve_type_expr_subst(payload_ty, &subst)
                else {
                    continue;
                };
                if let Some(spec) =
                    self.enum_payload_spec(&payload_ty, visiting, depth + 1)
                {
                    specs.push((index as u32, spec));
                }
            }
            if !specs.is_empty() {
                variants.push((tag as u32, specs));
            }
        }
        visiting.pop();
        variants
    }

    fn enum_payload_spec(
        &self,
        ty: &MirTy,
        visiting: &mut Vec<String>,
        depth: usize,
    ) -> Option<EnumPayloadSpec> {
        if self.is_map_value(ty) {
            return Some(EnumPayloadSpec::Map(ty.clone()));
        }
        let MirTy::Ptr(inner) = ty else {
            return None;
        };
        if matches!(inner.as_ref(), MirTy::Enum(_))
            && !self
                .enum_carried_payloads_inner(ty, visiting, depth)
                .is_empty()
        {
            return Some(EnumPayloadSpec::Enum(ty.clone()));
        }
        None
    }

    /// Enum/`Option`/`Result` variants whose payload is directly an array value,
    /// in declaration order as `(tag, [(payload index, payload type)])` (v0.5
    /// M23C 48th slice). Nested enum payloads are not traversed, and this is
    /// deliberately separate from [`Self::enum_carried_payloads`] so map and
    /// aggregate-array predicates keep their existing meaning.
    fn enum_array_payloads(&self, ty: &MirTy) -> Vec<(u32, Vec<(u32, MirTy)>)> {
        let MirTy::Ptr(inner) = ty else {
            return Vec::new();
        };
        let MirTy::Enum(name) = inner.as_ref() else {
            return Vec::new();
        };
        let base = base_type_name(name);
        if base == "Option" || base == "Result" {
            let args = canonical_type_args(name).unwrap_or_default();
            let payloads: Vec<(u32, MirTy)> = if base == "Option" {
                args.first()
                    .map(|payload| vec![(0, payload.clone())])
                    .unwrap_or_default()
            } else {
                let mut payloads = Vec::new();
                if let Some(payload) = args.first() {
                    payloads.push((0, payload.clone()));
                }
                if let Some(payload) = args.get(1) {
                    payloads.push((1, payload.clone()));
                }
                payloads
            };
            let mut variants = Vec::new();
            for (tag, payload_ty) in payloads {
                if self.is_array_value(&payload_ty) {
                    variants.push((tag, vec![(0, payload_ty)]));
                }
            }
            return variants;
        }
        let Some(definition) = self.decls.enums.get(base) else {
            return Vec::new();
        };
        let mut subst = self.generic_subst.clone();
        if let Some(args) = canonical_type_args(name) {
            for (generic, arg) in definition.generics.iter().zip(args) {
                subst.insert(generic.clone(), arg);
            }
        }
        let mut variants = Vec::new();
        for (tag, (_, payload)) in definition.variants.iter().enumerate() {
            let mut specs = Vec::new();
            for (index, payload_ty) in payload.iter().enumerate() {
                let Ok(payload_ty) = self.resolve_type_expr_subst(payload_ty, &subst)
                else {
                    continue;
                };
                if self.is_array_value(&payload_ty) {
                    specs.push((index as u32, payload_ty));
                }
            }
            if !specs.is_empty() {
                variants.push((tag as u32, specs));
            }
        }
        variants
    }

    /// True for `ptr<[Map]>` / `ptr<[Map; N]>` values (M23C 38th slice).
    fn is_map_array(&self, ty: &MirTy) -> bool {
        array_element_ty(ty)
            .map(|elem| self.is_map_value(&elem))
            .unwrap_or(false)
    }

    /// True when `ty` is an array value whose element is itself an array
    /// value (`ptr<[ptr<[T]>]>`), v0.5 M23C 47th slice. The buffer owns one
    /// 16-byte shell per element; element kinds 3/4 drive the release.
    fn is_nested_array(&self, ty: &MirTy) -> bool {
        array_element_ty(ty)
            .map(|elem| array_element_ty(&elem).is_some())
            .unwrap_or(false)
    }

    /// Buffer element kind passed to `ArrayNew`/`ensure_unique`/`push`/`slice`
    /// (v0.5 M23C 38th/47th slices): 1 `String`, 2 direct `Map`, 3 nested array
    /// shell that also returns its buffer reference, 4 nested `[String]` shell
    /// (only the shell is freed), 0 otherwise.
    fn array_elem_kind(&self, elem: &MirTy) -> i64 {
        if matches!(elem, MirTy::String) {
            1
        } else if self.is_map_value(elem) {
            2
        } else if array_element_ty(elem).is_some() {
            if matches!(array_element_ty(elem), Some(MirTy::String)) {
                4
            } else {
                3
            }
        } else {
            0
        }
    }

    /// True for arrays whose element is a struct/enum carrying `Map` leaves
    /// (M23C 40th slice). Direct `[Map]` arrays keep the buffer reference-count
    /// path and are excluded here.
    fn is_agg_array(&self, ty: &MirTy) -> bool {
        let Some(elem) = array_element_ty(ty) else {
            return false;
        };
        if self.is_map_value(&elem) {
            return false;
        }
        self.value_carries_map(&elem)
    }

    /// True for a struct/enum value that itself carries `Map` leaves (M23C
    /// 40th slice).
    fn value_carries_map(&self, ty: &MirTy) -> bool {
        if self.is_struct_value(ty) {
            return !self.struct_map_leaves(ty).is_empty();
        }
        if let MirTy::Ptr(inner) = ty {
            if matches!(inner.as_ref(), MirTy::Enum(_)) {
                return !self.enum_carried_payloads(ty).is_empty();
            }
        }
        false
    }

    /// True when an aggregate binding (not a bare `Map`) owns map leaves that
    /// must be snapshotted/released (M23C 39th slice).
    fn aggregate_carries_map(&self, ty: &MirTy) -> bool {
        if self.is_map_value(ty) {
            return false;
        }
        if self.is_map_array(ty) {
            return true;
        }
        if self.is_agg_array(ty) {
            return true;
        }
        if self.is_struct_value(ty) {
            return !self.struct_map_leaves(ty).is_empty();
        }
        !self.enum_carried_payloads(ty).is_empty()
    }

    /// Emit the field-access chain that extracts one map leaf from a struct
    /// value. A direct `Map` field is one `FieldGet`, matching M23C 38th
    /// slice byte-for-byte.
    fn emit_leaf_value(&mut self, value: VReg, leaf: &MapLeaf) -> VReg {
        let mut current = value;
        for (offset, field_ty) in &leaf.steps {
            let dst = self.temp();
            self.emit(MirInstr::FieldGet {
                dst,
                ty: field_ty.clone(),
                base: current,
                offset: *offset,
            });
            current = dst;
        }
        current
    }

    /// Release one array shell owned by a container: drop one buffer reference
    /// and free the 16-byte shell (v0.5 M23C 48th slice). A plain `[String]`
    /// buffer is kept process-lifetime (its elements were transferred without
    /// a retain), matching the local/parameter/argument shell rule.
    fn emit_array_shell_release(&mut self, value: VReg, ty: &MirTy) {
        if self.releases_array_buffer(ty) {
            self.call_void("tess_array_release", vec![value]);
        }
        self.call_void("tess_free", vec![value]);
    }

    /// Release the direct array payloads of an enum/`Option`/`Result` value by
    /// tag (v0.5 M23C 48th slice). Construction already normalised payload
    /// ownership through `store_carried_value`, so only the release path is
    /// emitted; nested enum payloads stay process-lifetime.
    fn emit_enum_array_release(&mut self, value: VReg, ty: &MirTy) {
        let variants = self.enum_array_payloads(ty);
        if variants.is_empty() {
            return;
        }
        let tag = self.temp();
        self.emit(MirInstr::EnumTag {
            dst: tag,
            ty: MirTy::I64,
            value,
        });
        let done = self.new_block();
        let variant_count = variants.len();
        for (index, (variant_tag, payloads)) in variants.into_iter().enumerate() {
            let case = self.new_block();
            let next = if index + 1 == variant_count {
                done
            } else {
                self.new_block()
            };
            let tag_value = self.temp();
            self.emit(MirInstr::Const {
                dst: tag_value,
                ty: MirTy::I64,
                value: Const::Int(variant_tag as i64),
            });
            let cond = self.temp();
            self.emit(MirInstr::Compare {
                dst: cond,
                ty: MirTy::I64,
                pred: CmpPred::Eq,
                lhs: tag,
                rhs: tag_value,
            });
            self.terminate(Terminator::CondBr {
                cond,
                then_block: case,
                else_block: next,
            });
            self.switch_to(case);
            for (payload_index, payload_ty) in payloads {
                let payload = self.temp();
                self.emit(MirInstr::EnumPayload {
                    dst: payload,
                    ty: payload_ty.clone(),
                    value,
                    index: payload_index,
                });
                self.emit_array_shell_release(payload, &payload_ty);
            }
            self.terminate(Terminator::Goto(done));
            self.switch_to(next);
        }
        self.switch_to(done);
    }

    /// Emit a tag dispatch that retains or releases the map payloads of an
    /// enum/`Option`/`Result` value, recursing into nested enum payloads
    /// (M23C 39th slice).
    fn emit_enum_carried_dispatch(&mut self, value: VReg, ty: &MirTy, retain: bool) {
        let variants = self.enum_carried_payloads(ty);
        if variants.is_empty() {
            return;
        }
        let tag = self.temp();
        self.emit(MirInstr::EnumTag {
            dst: tag,
            ty: MirTy::I64,
            value,
        });
        let done = self.new_block();
        let variant_count = variants.len();
        for (index, (variant_tag, payloads)) in variants.into_iter().enumerate() {
            let case = self.new_block();
            let next = if index + 1 == variant_count {
                done
            } else {
                self.new_block()
            };
            let tag_value = self.temp();
            self.emit(MirInstr::Const {
                dst: tag_value,
                ty: MirTy::I64,
                value: Const::Int(variant_tag as i64),
            });
            let cond = self.temp();
            self.emit(MirInstr::Compare {
                dst: cond,
                ty: MirTy::I64,
                pred: CmpPred::Eq,
                lhs: tag,
                rhs: tag_value,
            });
            self.terminate(Terminator::CondBr {
                cond,
                then_block: case,
                else_block: next,
            });
            self.switch_to(case);
            for (payload_index, spec) in payloads {
                let payload_ty = match &spec {
                    EnumPayloadSpec::Map(ty) | EnumPayloadSpec::Enum(ty) => {
                        ty.clone()
                    }
                };
                let payload = self.temp();
                self.emit(MirInstr::EnumPayload {
                    dst: payload,
                    ty: payload_ty.clone(),
                    value,
                    index: payload_index,
                });
                match spec {
                    EnumPayloadSpec::Map(_) => {
                        if retain {
                            self.emit_map_retain(payload);
                        } else {
                            self.emit_map_release_value(payload);
                        }
                    }
                    EnumPayloadSpec::Enum(_) => {
                        self.emit_enum_carried_dispatch(payload, &payload_ty, retain);
                    }
                }
            }
            self.terminate(Terminator::Goto(done));
            self.switch_to(next);
        }
        self.switch_to(done);
    }

    /// Classify an aggregate value binding (M23C 38th/39th slices). Returns the
    /// value to store (borrowed map arrays are cloned) and the ownership kind.
    fn setup_agg_binding(
        &mut self,
        ty: &MirTy,
        value: VReg,
        owned: bool,
        span: Span,
    ) -> (VReg, AggKind) {
        if self.is_struct_value(ty) {
            let leaves = self.struct_map_leaves(ty);
            if !leaves.is_empty() {
                let mut snapshots = Vec::with_capacity(leaves.len());
                for leaf in leaves {
                    let field = self.emit_leaf_value(value, &leaf);
                    let stored = match leaf.kind {
                        LeafKind::Map => {
                            if !owned {
                                self.emit_map_retain(field);
                            }
                            field
                        }
                        LeafKind::Array => {
                            if owned {
                                field
                            } else {
                                self.clone_array_value(field, &leaf.ty)
                            }
                        }
                        LeafKind::Enum => {
                            if !owned {
                                self.emit_enum_carried_dispatch(
                                    field,
                                    &leaf.ty,
                                    true,
                                );
                            }
                            field
                        }
                    };
                    let slot_name = format!("snap_{}", leaf.names.join("_"));
                    let slot = self.alloc_slot(leaf.ty.clone(), slot_name);
                    let addr = self.emit_stack_addr(slot, leaf.ty.clone(), span);
                    self.emit(MirInstr::Store {
                        ty: leaf.ty.clone(),
                        ptr: addr,
                        value: stored,
                    });
                    snapshots.push(AggSnapshot {
                        names: leaf.names,
                        slot,
                        kind: leaf.kind,
                        ty: leaf.ty,
                        escaped: false,
                    });
                }
                return (value, AggKind::Struct(snapshots));
            }
        }
        if !self.enum_carried_payloads(ty).is_empty() {
            if !owned {
                self.emit_enum_carried_dispatch(value, ty, true);
            }
            return (value, AggKind::Enum);
        }
        if self.is_map_array(ty) {
            let stored = if owned {
                value
            } else {
                self.clone_array_value(value, ty)
            };
            return (stored, AggKind::Array);
        }
        if self.is_agg_array(ty) {
            // Only a freshly owned buffer can be released element by element;
            // a borrowed source is cloned for value semantics but stays
            // untracked so mutating an alias can never dangle (M23C 40th
            // slice).
            if owned {
                return (value, AggKind::Array);
            }
            return (self.clone_array_value(value, ty), AggKind::None);
        }
        (value, AggKind::None)
    }

    /// A composite value produced by a constructor, literal or `?` owns its
    /// carried map references; a path/field/index read is borrowed.
    fn agg_expr_owned(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Call { .. }
            | ExprKind::StructLiteral { .. }
            | ExprKind::Array(_)
            | ExprKind::ArrayRepeat { .. }
            | ExprKind::Try(_) => true,
            // A fresh temporary Option/Result payload extraction transfers the
            // payload's carried Map references rather than adding a retain
            // (v0.5 M23C 94th slice).
            ExprKind::MethodCall { .. } => {
                self.fresh_payload_object_owned(expr)
            }
            ExprKind::Paren(inner) => self.agg_expr_owned(inner),
            _ => false,
        }
    }

    fn load_slot_value(&mut self, slot: SlotId, ty: &MirTy) -> VReg {
        let addr = self.emit_stack_addr(slot, ty.clone(), Span::default());
        let value = self.temp();
        self.emit(MirInstr::Load {
            dst: value,
            ty: ty.clone(),
            ptr: addr,
        });
        value
    }

    fn release_agg_binding(&mut self, binding: &AggBinding) {
        if binding.escaped {
            return;
        }
        if !binding.snapshots.is_empty() {
            for snapshot in binding.snapshots.iter().rev() {
                if snapshot.escaped {
                    continue;
                }
                match snapshot.kind {
                    LeafKind::Map => {
                        self.emit_map_release_slot(snapshot.slot, &snapshot.ty)
                    }
                    LeafKind::Array => {
                        let value =
                            self.load_slot_value(snapshot.slot, &snapshot.ty);
                        // The snapshot owns its own shell (a borrowed source
                        // was cloned at binding time), so release the buffer
                        // reference and free the shell (v0.5 M23C 48th slice).
                        self.emit_array_shell_release(value, &snapshot.ty);
                    }
                    LeafKind::Enum => {
                        let value =
                            self.load_slot_value(snapshot.slot, &snapshot.ty);
                        self.emit_enum_carried_dispatch(
                            value,
                            &snapshot.ty,
                            false,
                        );
                    }
                }
            }
        } else {
            match &binding.ty {
                MirTy::Ptr(inner)
                    if matches!(inner.as_ref(), MirTy::Enum(_))
                        && !self.enum_carried_payloads(&binding.ty).is_empty() =>
                {
                    let value = self.load_slot_value(binding.slot, &binding.ty);
                    self.emit_enum_carried_dispatch(
                        value,
                        &binding.ty,
                        false,
                    );
                }
                _ if self.is_map_array(&binding.ty) && binding.walk => {
                    let value = self.load_slot_value(binding.slot, &binding.ty);
                    self.call_void("tess_array_release", vec![value]);
                }
                _ if self.is_agg_array(&binding.ty) && binding.walk => {
                    let value = self.load_slot_value(binding.slot, &binding.ty);
                    self.emit_agg_array_release(value, &binding.ty);
                }
                _ => {}
            }
        }
        // The binding owns the heap block itself (v0.5 M23C 41st slice). Free
        // it after snapshot/tag releases, which read the object's fields;
        // direct array fields/payloads release their shells first (v0.5 M23C
        // 48th slice). Nested objects and strings stay process-lifetime.
        if binding.object {
            let value = self.load_slot_value(binding.slot, &binding.ty);
            // Nested objects created by fresh initializers at any depth release
            // their own children first, then their direct array shells and
            // their blocks before the root block is freed (v0.5 M23C
            // 49th/50th/51st slices). A nested read/assignment disables this.
            if !binding.nested_escaped {
                self.emit_nested_children_release(
                    value,
                    &binding.ty,
                    -1,
                    &binding.nested_slots,
                );
            }
            if self.is_struct_value(&binding.ty) {
                for (offset, field_ty) in self.struct_array_fields(&binding.ty) {
                    let field = self.temp();
                    self.emit(MirInstr::FieldGet {
                        dst: field,
                        ty: field_ty.clone(),
                        base: value,
                        offset,
                    });
                    self.emit_array_shell_release(field, &field_ty);
                }
            } else {
                self.emit_enum_array_release(value, &binding.ty);
            }
            self.call_void("tess_free", vec![value]);
        }
        // The binding owns its own 16-byte array shell (v0.5 M23C 43rd
        // slice). `[Map]` and aggregate arrays already dropped the buffer
        // reference in the branches above; plain arrays still own one buffer
        // reference that must be released before the shell is freed.
        if binding.shell {
            let value = self.load_slot_value(binding.slot, &binding.ty);
            let buffer_released = binding.walk
                && (self.is_map_array(&binding.ty)
                    || self.is_agg_array(&binding.ty));
            if !buffer_released && self.releases_array_buffer(&binding.ty) {
                self.call_void("tess_array_release", vec![value]);
            }
            self.call_void("tess_free", vec![value]);
        }
    }

    fn emit_string_release_value(&mut self, value: VReg) {
        self.call_void("tess_str_release", vec![value]);
    }

    fn emit_string_release_slot(&mut self, slot: SlotId, ty: &MirTy) {
        let value = self.load_slot_value(slot, ty);
        self.emit_string_release_value(value);
    }

    fn release_frame_strings(&mut self, strings: &[StrBinding]) {
        for binding in strings.iter().rev() {
            if !binding.escaped {
                self.emit_string_release_slot(binding.slot, &MirTy::String);
            }
        }
    }

    /// Release owned `String` locals in the frames above `depth` before a
    /// `break` or `continue` jumps out of them (v0.6.16).
    fn release_strings_above(&mut self, depth: usize) {
        if self.is_terminated() || self.scope_frames.len() <= depth {
            return;
        }
        let strings: Vec<StrBinding> = self
            .scope_frames
            .iter()
            .skip(depth)
            .rev()
            .flat_map(|frame| frame.strings.iter().rev().cloned())
            .collect();
        for binding in &strings {
            if !binding.escaped {
                self.emit_string_release_slot(binding.slot, &MirTy::String);
            }
        }
    }

    /// Release every owned `String` local before a `return`, skipping the slot
    /// whose ownership is transferred to the caller (v0.6.16).
    fn release_strings_for_return(&mut self, skip_slot: Option<SlotId>) {
        let strings: Vec<StrBinding> = self
            .scope_frames
            .iter()
            .rev()
            .flat_map(|frame| frame.strings.iter().rev().cloned())
            .filter(|binding| {
                Some(binding.slot) != skip_slot
                    && !self.return_skip_slots.contains(&binding.slot)
            })
            .collect();
        for binding in &strings {
            if !binding.escaped {
                self.emit_string_release_slot(binding.slot, &MirTy::String);
            }
        }
    }

    fn release_frame_aggs(&mut self, aggs: &[AggBinding]) {
        for binding in aggs.iter().rev() {
            self.release_agg_binding(binding);
        }
    }

    fn release_aggs_above(&mut self, depth: usize) {
        if self.is_terminated() || self.scope_frames.len() <= depth {
            return;
        }
        let aggs: Vec<AggBinding> = self
            .scope_frames
            .iter()
            .skip(depth)
            .rev()
            .flat_map(|frame| frame.aggs.iter().rev())
            .map(|binding| AggBinding {
                slot: binding.slot,
                ty: binding.ty.clone(),
                snapshots: binding.snapshots.clone(),
                escaped: binding.escaped,
                object: binding.object,
                shell: binding.shell,
                walk: binding.walk,
                nested_slots: binding.nested_slots.clone(),
                nested_escaped: binding.nested_escaped,
            })
            .collect();
        for binding in &aggs {
            self.release_agg_binding(binding);
        }
    }

    fn release_aggs_for_return(&mut self, skip_slot: Option<SlotId>) {
        let aggs: Vec<AggBinding> = self
            .scope_frames
            .iter()
            .rev()
            .flat_map(|frame| frame.aggs.iter().rev())
            .filter(|binding| Some(binding.slot) != skip_slot)
            .map(|binding| AggBinding {
                slot: binding.slot,
                ty: binding.ty.clone(),
                snapshots: binding.snapshots.clone(),
                escaped: binding.escaped,
                object: binding.object,
                shell: binding.shell,
                walk: binding.walk,
                nested_slots: binding.nested_slots.clone(),
                nested_escaped: binding.nested_escaped,
            })
            .collect();
        for binding in &aggs {
            self.release_agg_binding(binding);
        }
    }

    fn record_agg_binding(
        &mut self,
        slot: SlotId,
        ty: MirTy,
        agg: &AggKind,
        object: bool,
        shell: bool,
        walk: bool,
        nested_slots: Vec<OwnedNestedSlot>,
    ) {
        if matches!(agg, AggKind::None) && !object && !shell {
            return;
        }
        let snapshots = match agg {
            AggKind::Struct(snapshots) => snapshots.clone(),
            _ => Vec::new(),
        };
        if let Some(frame) = self.scope_frames.last_mut() {
            frame.aggs.push(AggBinding {
                slot,
                ty,
                snapshots,
                escaped: false,
                object,
                shell,
                walk,
                nested_slots,
                nested_escaped: false,
            });
        }
    }

    /// Replace the frame entry for a reassigned aggregate local.
    fn update_agg_binding(
        &mut self,
        slot: SlotId,
        ty: MirTy,
        agg: &AggKind,
        object: bool,
        shell: bool,
        walk: bool,
        nested_slots: Vec<OwnedNestedSlot>,
    ) {
        let snapshots = match agg {
            AggKind::Struct(snapshots) => snapshots.clone(),
            _ => Vec::new(),
        };
        for frame in self.scope_frames.iter_mut().rev() {
            if let Some(binding) = frame.aggs.iter_mut().find(|b| b.slot == slot) {
                binding.ty = ty;
                binding.snapshots = snapshots;
                binding.escaped = false;
                binding.object = object;
                binding.shell = shell;
                binding.walk = walk;
                binding.nested_slots = nested_slots;
                binding.nested_escaped = false;
                return;
            }
        }
    }

    /// Release the aggregate currently bound to `slot` before reassignment.
    fn release_agg_slot(
        &mut self,
        slot: SlotId,
        ty: &MirTy,
        snapshots: &[AggSnapshot],
        object: bool,
        shell: bool,
        walk: bool,
        nested_slots: &[OwnedNestedSlot],
        nested_escaped: bool,
    ) {
        let binding = AggBinding {
            slot,
            ty: ty.clone(),
            snapshots: snapshots.to_vec(),
            escaped: false,
            object,
            shell,
            walk,
            nested_slots: nested_slots.to_vec(),
            nested_escaped,
        };
        self.release_agg_binding(&binding);
    }

    fn emit_map_release_value(&mut self, value: VReg) {
        self.call_void("tess_map_release", vec![value]);
    }

    fn emit_map_release_slot(&mut self, slot: SlotId, ty: &MirTy) {
        let addr = self.emit_stack_addr(slot, ty.clone(), Span::default());
        let value = self.temp();
        self.emit(MirInstr::Load {
            dst: value,
            ty: ty.clone(),
            ptr: addr,
        });
        self.emit_map_release_value(value);
    }

    fn release_frame_maps(&mut self, maps: &[(SlotId, MirTy)]) {
        for (slot, ty) in maps.iter().rev() {
            self.emit_map_release_slot(*slot, ty);
        }
    }

    /// Release map locals in the frames above `depth` before a `break` or
    /// `continue` jumps out of them (the terminated block itself is not
    /// popped again).
    fn release_maps_above(&mut self, depth: usize) {
        if self.is_terminated() || self.scope_frames.len() <= depth {
            return;
        }
        let maps: Vec<(SlotId, MirTy)> = self
            .scope_frames
            .iter()
            .skip(depth)
            .rev()
            .flat_map(|frame| frame.maps.iter().rev().cloned())
            .collect();
        for (slot, ty) in maps {
            self.emit_map_release_slot(slot, &ty);
        }
    }

    /// Release every owned map local before a `return`, skipping the slot
    /// whose ownership is transferred to the caller (an owned local returned
    /// by value).
    fn release_maps_for_return(&mut self, skip_slot: Option<SlotId>) {
        let maps: Vec<(SlotId, MirTy)> = self
            .scope_frames
            .iter()
            .rev()
            .flat_map(|frame| frame.maps.iter().rev())
            .filter(|(slot, _)| Some(*slot) != skip_slot)
            .map(|(slot, ty)| (*slot, ty.clone()))
            .collect();
        for (slot, ty) in maps {
            self.emit_map_release_slot(slot, &ty);
        }
    }

    /// Release owned by-value array parameter shells at a function exit
    /// (v0.5 M23C 44th slice). `install_params` clones one shell per array
    /// parameter, so the callee owns it; releasing drops one buffer reference
    /// and frees the 16-byte shell. `[String]` buffers are kept because their
    /// elements are transferred without a retain (0.5.97 rule). Parameters
    /// marked `escaped` (forwarded to a user call, stored in a container, or
    /// reassigned inside an outer control-flow body) stay leak-safe. The slot
    /// transferred by `return x` is skipped.
    fn release_param_shells(&mut self, skip_slot: Option<SlotId>) {
        let params = self.param_shells.clone();
        for (name, slot) in params {
            if Some(slot) == skip_slot {
                continue;
            }
            let Some(info) = self
                .scopes
                .first()
                .and_then(|scope| scope.get(&name))
            else {
                continue;
            };
            if !info.owned_shell || info.escaped || info.slot != slot {
                continue;
            }
            let ty = info.ty.clone();
            let value = self.load_slot_value(slot, &ty);
            if self.releases_array_buffer(&ty) {
                self.call_void("tess_array_release", vec![value]);
            }
            self.call_void("tess_free", vec![value]);
        }
    }

    /// Copy-on-write value semantics (v0.5 M24 third slice): clone the 16-byte
    /// array shell so every binding owns its own `{len, data}` header while the
    /// buffer stays shared until the first write. Mirrors
    /// `compiler-tess/src/110_lower.tess` instruction for instruction.
    fn clone_array_value(&mut self, value: VReg, ty: &MirTy) -> VReg {
        // Array values are `ptr<[T]>` (a 16-byte shell on the heap); `&[T]`
        // references are `ptr<ptr<[T]>>` and are not copied.
        let is_array_value = matches!(
            ty,
            MirTy::Ptr(inner)
                if matches!(inner.as_ref(), MirTy::Array(_) | MirTy::ArrayN(_, _))
        );
        if !is_array_value {
            return value;
        }
        let eight = self.temp();
        self.emit(MirInstr::Const {
            dst: eight,
            ty: MirTy::I64,
            value: Const::Int(8),
        });
        self.call_value("tess_array_clone", vec![value, eight], ty.clone())
    }

    /// Write barrier for COW arrays: give the shell an exclusive buffer before
    /// mutating its elements. Callers mirror this in the bootstrap lowering.
    /// Element kind passed to `tess_mir_array_push` (see `array_elem_kind`).
    /// Growth retains copied elements by kind.
    fn elem_kind_reg(&mut self, elem: &MirTy) -> VReg {
        let kind = self.array_elem_kind(elem);
        let dst = self.temp();
        self.emit(MirInstr::Const {
            dst,
            ty: MirTy::I64,
            value: Const::Int(kind),
        });
        dst
    }

    fn ensure_unique_array(&mut self, array: VReg, elem: &MirTy) {
        let eight = self.temp();
        self.emit(MirInstr::Const {
            dst: eight,
            ty: MirTy::I64,
            value: Const::Int(8),
        });
        let kind = self.temp();
        let elem_kind = self.array_elem_kind(elem);
        self.emit(MirInstr::Const {
            dst: kind,
            ty: MirTy::I64,
            value: Const::Int(elem_kind),
        });
        self.call_void("tess_array_ensure_unique", vec![array, eight, kind]);
    }

    fn string_const(&mut self, text: &str) -> VReg {
        let dst = self.temp();
        self.emit(MirInstr::Const {
            dst,
            ty: MirTy::String,
            value: Const::Str(text.to_string()),
        });
        dst
    }

    fn lower_format(&mut self, expr: &Expr, args: &[Expr]) -> Result<VReg, Diagnostic> {
        let Some(first) = args.first() else {
            return Err(Diagnostic::error(
                "E4002",
                "`format` expects a format string",
                expr.span,
            ));
        };
        let ExprKind::Str(template) = &first.kind else {
            return Err(Diagnostic::error(
                "E4008",
                "`format` requires a string literal template",
                first.span,
            ));
        };
        let parts = parse_format_template(template);
        let holes = parts
            .iter()
            .filter(|part| matches!(part, FormatPart::Hole))
            .count();
        if holes != args.len().saturating_sub(1) {
            return Err(Diagnostic::error(
                "E4002",
                format!(
                    "format template has {holes} placeholder(s), but {} value(s) were provided",
                    args.len() - 1
                ),
                expr.span,
            ));
        }
        let mut result: Option<VReg> = None;
        let mut result_owned = false;
        let mut hole = 1usize;
        for part in parts {
            let (piece, piece_owned) = match part {
                FormatPart::Text(text) => (self.string_const(&text), false),
                FormatPart::Hole => {
                    let argument = &args[hole];
                    let owns = match self.expr_ty(argument, None) {
                        Some(MirTy::String) => self.allocates_string(argument),
                        Some(_) => true,
                        None => false,
                    };
                    let value = self.lower_format_argument(argument)?;
                    hole += 1;
                    (value, owns)
                }
            };
            result = match result {
                None => {
                    result_owned = piece_owned;
                    Some(piece)
                }
                Some(previous) => {
                    let dst = self.call_value(
                        "tess_str_concat",
                        vec![previous, piece],
                        MirTy::String,
                    );
                    // The concatenation copies both operands; release freshly
                    // allocated intermediate pieces immediately (v0.6.16).
                    if result_owned {
                        self.emit_string_release_value(previous);
                    }
                    if piece_owned {
                        self.emit_string_release_value(piece);
                    }
                    result_owned = true;
                    Some(dst)
                }
            };
        }
        Ok(result.unwrap_or_else(|| self.string_const("")))
    }

    fn lower_format_argument(&mut self, argument: &Expr) -> Result<VReg, Diagnostic> {
        let ty = self
            .expr_ty(argument, None)
            .ok_or_else(|| Diagnostic::error("E4001", "cannot format this value", argument.span))?;
        let value = self.lower_expr(argument, Some(&ty))?;
        match ty {
            MirTy::String => Ok(value),
            ty if ty.is_integer() => {
                let widened = if ty == MirTy::I64 {
                    value
                } else {
                    let dst = self.temp();
                    self.emit(MirInstr::Cast {
                        dst,
                        kind: if ty.is_signed() {
                            CastKind::SExt
                        } else {
                            CastKind::ZExt
                        },
                        from: ty,
                        to: MirTy::I64,
                        value,
                    });
                    dst
                };
                Ok(self.call_value("tess_i64_to_str", vec![widened], MirTy::String))
            }
            MirTy::Bool => Ok(self.call_value("tess_bool_to_str", vec![value], MirTy::String)),
            MirTy::F32 => Ok(self.call_value("tess_f32_to_str", vec![value], MirTy::String)),
            MirTy::F64 => Ok(self.call_value("tess_f64_to_str", vec![value], MirTy::String)),
            MirTy::Char => Ok(self.call_value("tess_char_to_str", vec![value], MirTy::String)),
            other => Err(Diagnostic::error(
                "E4001",
                format!("cannot format a value of type `{other}`"),
                argument.span,
            )),
        }
    }

    fn lower_assert(&mut self, expr: &Expr, args: &[Expr]) -> Result<VReg, Diagnostic> {
        if args.is_empty() || args.len() > 2 {
            return Err(Diagnostic::error(
                "E4002",
                "`assert` expects 1 or 2 arguments",
                expr.span,
            ));
        }
        if self.expr_ty(&args[0], None) != Some(MirTy::Bool) {
            return Err(Diagnostic::error(
                "E4001",
                "`assert` expects a Bool",
                args[0].span,
            ));
        }
        let condition = self.lower_expr(&args[0], Some(&MirTy::Bool))?;
        let ok_block = self.new_block();
        let fail_block = self.new_block();
        self.terminate(Terminator::CondBr {
            cond: condition,
            then_block: ok_block,
            else_block: fail_block,
        });
        self.switch_to(fail_block);
        let message = match args.get(1) {
            Some(message) => self.lower_expr(message, Some(&MirTy::String))?,
            None => self.string_const("assertion failed"),
        };
        self.emit(MirInstr::Call {
            dst: None,
            symbol: "tess_panic".to_string(),
            args: vec![message],
            ret: MirTy::Unit,
        });
        self.terminate(Terminator::Unreachable);
        self.switch_to(ok_block);
        let dst = self.temp();
        self.emit(MirInstr::Const {
            dst,
            ty: MirTy::Unit,
            value: Const::Unit,
        });
        Ok(dst)
    }

    // -- builtin `std::fs` calls (M22O) -----------------------------------

    /// Lower a `std::fs` builtin. Returns `None` for names that are not part
    /// of the filesystem surface, so the generic call lowering still handles
    /// them. String arguments are marshalled to the runtime `(data, len)`
    /// ABI; `Result` values are built with explicit MIR control flow and a
    /// stack-slot merge (MIR has no phi nodes).
    fn lower_std_fs(
        &mut self,
        expr: &Expr,
        function: &str,
        args: &[Expr],
    ) -> Result<Option<VReg>, Diagnostic> {
        if !matches!(
            function,
            "read_text"
                | "write_text"
                | "write_bytes"
                | "copy"
                | "exists"
                | "is_dir"
                | "mkdir"
                | "remove"
                | "list_dir"
        ) {
            return Ok(None);
        }
        let result_ty = self
            .expr_ty(expr, None)
            .ok_or_else(|| Diagnostic::error("E4008", "unknown call result type", expr.span))?;
        match function {
            "mkdir" => {
                self.expect_std_args(function, args, 1, expr.span)?;
                let path = self.lower_expr(&args[0], Some(&MirTy::String))?;
                let (data, len) = self.string_parts(path);
                let status = self.call_value("tess_fs_mkdir", vec![data, len], MirTy::I64);
                Ok(Some(self.finish_unit_result(result_ty, status, expr.span)?))
            }
            "exists" | "is_dir" => {
                self.expect_std_args(function, args, 1, expr.span)?;
                let path = self.lower_expr(&args[0], Some(&MirTy::String))?;
                let (data, len) = self.string_parts(path);
                let symbol = if function == "exists" {
                    "tess_fs_exists"
                } else {
                    "tess_fs_is_dir"
                };
                let status = self.call_value(symbol, vec![data, len], MirTy::I64);
                let zero = self.int_const(0);
                let dst = self.temp();
                self.emit(MirInstr::Compare {
                    dst,
                    ty: MirTy::I64,
                    pred: CmpPred::Ne,
                    lhs: status,
                    rhs: zero,
                });
                Ok(Some(dst))
            }
            "write_text" => {
                self.expect_std_args(function, args, 2, expr.span)?;
                let path = self.lower_expr(&args[0], Some(&MirTy::String))?;
                let text = self.lower_expr(&args[1], Some(&MirTy::String))?;
                let (path_data, path_len) = self.string_parts(path);
                let (text_data, text_len) = self.string_parts(text);
                let status = self.call_value(
                    "tess_fs_write_text",
                    vec![path_data, path_len, text_data, text_len],
                    MirTy::I64,
                );
                Ok(Some(self.finish_unit_result(result_ty, status, expr.span)?))
            }
            "write_bytes" => {
                self.expect_std_args(function, args, 2, expr.span)?;
                let path = self.lower_expr(&args[0], Some(&MirTy::String))?;
                let bytes = self.lower_expr(&args[1], Some(&MirTy::Array(Box::new(MirTy::U8))))?;
                let (path_data, path_len) = self.string_parts(path);
                let length = self.temp();
                self.emit(MirInstr::ArrayLen {
                    dst: length,
                    ty: MirTy::I64,
                    array: bytes,
                });
                let data_ptr = self.temp();
                self.emit(MirInstr::PtrOffset {
                    dst: data_ptr,
                    ty: MirTy::Ptr(Box::new(MirTy::I64)),
                    base: bytes,
                    offset: 8,
                });
                let data = self.temp();
                self.emit(MirInstr::Load {
                    dst: data,
                    ty: MirTy::I64,
                    ptr: data_ptr,
                });
                let status = self.call_value(
                    "tess_fs_write_bytes",
                    vec![path_data, path_len, data, length],
                    MirTy::I64,
                );
                Ok(Some(self.finish_unit_result(result_ty, status, expr.span)?))
            }
            "copy" => {
                self.expect_std_args(function, args, 2, expr.span)?;
                let from = self.lower_expr(&args[0], Some(&MirTy::String))?;
                let to = self.lower_expr(&args[1], Some(&MirTy::String))?;
                let (from_data, from_len) = self.string_parts(from);
                let (to_data, to_len) = self.string_parts(to);
                let status = self.call_value(
                    "tess_fs_copy",
                    vec![from_data, from_len, to_data, to_len],
                    MirTy::I64,
                );
                Ok(Some(self.finish_unit_result(result_ty, status, expr.span)?))
            }
            "remove" => {
                self.expect_std_args(function, args, 1, expr.span)?;
                let path = self.lower_expr(&args[0], Some(&MirTy::String))?;
                let (data, len) = self.string_parts(path);
                let status = self.call_value("tess_fs_remove", vec![data, len], MirTy::I64);
                Ok(Some(self.finish_unit_result(result_ty, status, expr.span)?))
            }
            "read_text" => {
                self.expect_std_args(function, args, 1, expr.span)?;
                let path = self.lower_expr(&args[0], Some(&MirTy::String))?;
                let (data, len) = self.string_parts(path);
                let out_slot = self.alloc_slot(MirTy::I64, "std_fs_out_len".to_string());
                let out_ptr = self.emit_stack_addr(out_slot, MirTy::I64, expr.span);
                let buffer =
                    self.call_value("tess_fs_read_text", vec![data, len, out_ptr], MirTy::I64);
                let zero = self.int_const(0);
                let is_null = self.temp();
                self.emit(MirInstr::Compare {
                    dst: is_null,
                    ty: MirTy::I64,
                    pred: CmpPred::Eq,
                    lhs: buffer,
                    rhs: zero,
                });
                let ok_ty = result_ty.clone();
                let span = expr.span;
                let value = self.build_result(&result_ty, is_null, span, move |this| {
                    let out_ptr = this.emit_stack_addr(out_slot, MirTy::I64, span);
                    let length = this.temp();
                    this.emit(MirInstr::Load {
                        dst: length,
                        ty: MirTy::I64,
                        ptr: out_ptr,
                    });
                    let text = this.call_value("tess_str_new", vec![buffer, length], MirTy::String);
                    this.call_void("tess_free", vec![buffer]);
                    Ok(this.make_enum(&ok_ty, 0, vec![text]))
                })?;
                Ok(Some(value))
            }
            "list_dir" => {
                self.expect_std_args(function, args, 1, expr.span)?;
                let path = self.lower_expr(&args[0], Some(&MirTy::String))?;
                let (data, len) = self.string_parts(path);
                let array = self.call_value("tess_fs_list_dir", vec![data, len], MirTy::I64);
                let zero = self.int_const(0);
                let is_null = self.temp();
                self.emit(MirInstr::Compare {
                    dst: is_null,
                    ty: MirTy::I64,
                    pred: CmpPred::Eq,
                    lhs: array,
                    rhs: zero,
                });
                let ok_ty = result_ty.clone();
                let span = expr.span;
                let value = self.build_result(&result_ty, is_null, span, move |this| {
                    let array_ty = MirTy::Array(Box::new(MirTy::String));
                    let dst = this.temp();
                    this.emit(MirInstr::Cast {
                        dst,
                        from: MirTy::I64,
                        to: array_ty,
                        kind: CastKind::Bitcast,
                        value: array,
                    });
                    Ok(this.make_enum(&ok_ty, 0, vec![dst]))
                })?;
                Ok(Some(value))
            }
            _ => Ok(None),
        }
    }

    // -- builtin `std::process` calls (M22P) ---------------------------------

    /// Lower a `std::process` builtin. `run` builds a `Result<Output, Error>`
    /// with the shared explicit-control-flow helper; the streaming helpers map
    /// one-to-one onto the runtime primitives.
    fn lower_std_process(
        &mut self,
        expr: &Expr,
        function: &str,
        args: &[Expr],
    ) -> Result<Option<VReg>, Diagnostic> {
        if !matches!(
            function,
            "run"
                | "spawn"
                | "poll"
                | "read"
                | "write"
                | "wait"
                | "close_stdin"
                | "stdin_read"
                | "stdout_write"
        ) {
            return Ok(None);
        }
        let list_ty = MirTy::ptr(MirTy::Array(Box::new(MirTy::String)));
        match function {
            "run" => {
                self.expect_std_args(function, args, 2, expr.span)?;
                let program = self.lower_expr(&args[0], Some(&MirTy::String))?;
                let list = self.lower_expr(&args[1], Some(&list_ty))?;
                let (data, len) = self.string_parts(program);
                let result = self.call_value("tess_process_run", vec![data, len, list], MirTy::I64);
                let zero = self.int_const(0);
                let is_null = self.temp();
                self.emit(MirInstr::Compare {
                    dst: is_null,
                    ty: MirTy::I64,
                    pred: CmpPred::Eq,
                    lhs: result,
                    rhs: zero,
                });
                let result_ty = self.expr_ty(expr, None).ok_or_else(|| {
                    Diagnostic::error("E4008", "unknown call result type", expr.span)
                })?;
                let span = expr.span;
                let ok_ty = result_ty.clone();
                let value = self.build_result(&result_ty, is_null, span, move |this| {
                    let output_ty = MirTy::ptr(MirTy::Struct("Output".to_string()));
                    let dst = this.temp();
                    this.emit(MirInstr::Cast {
                        dst,
                        from: MirTy::I64,
                        to: output_ty,
                        kind: CastKind::Bitcast,
                        value: result,
                    });
                    Ok(this.make_enum(&ok_ty, 0, vec![dst]))
                })?;
                Ok(Some(value))
            }
            "spawn" => {
                self.expect_std_args(function, args, 2, expr.span)?;
                let program = self.lower_expr(&args[0], Some(&MirTy::String))?;
                let list = self.lower_expr(&args[1], Some(&list_ty))?;
                let (data, len) = self.string_parts(program);
                Ok(Some(self.call_value(
                    "tess_proc_spawn",
                    vec![data, len, list],
                    MirTy::I64,
                )))
            }
            "poll" => {
                self.expect_std_args(function, args, 2, expr.span)?;
                let handle = self.lower_expr(&args[0], Some(&MirTy::I64))?;
                let timeout = self.lower_expr(&args[1], Some(&MirTy::I64))?;
                Ok(Some(self.call_value(
                    "tess_stdio_poll",
                    vec![handle, timeout],
                    MirTy::I64,
                )))
            }
            "read" => {
                self.expect_std_args(function, args, 2, expr.span)?;
                let handle = self.lower_expr(&args[0], Some(&MirTy::I64))?;
                let max = self.lower_expr(&args[1], Some(&MirTy::I64))?;
                let out_slot = self.alloc_slot(MirTy::I64, "std_process_out_len".to_string());
                let out_ptr = self.emit_stack_addr(out_slot, MirTy::I64, expr.span);
                Ok(Some(self.call_value(
                    "tess_proc_read_chunk",
                    vec![handle, max, out_ptr],
                    MirTy::String,
                )))
            }
            "write" => {
                self.expect_std_args(function, args, 2, expr.span)?;
                let handle = self.lower_expr(&args[0], Some(&MirTy::I64))?;
                let text = self.lower_expr(&args[1], Some(&MirTy::String))?;
                Ok(Some(self.call_value(
                    "tess_proc_write_str",
                    vec![handle, text],
                    MirTy::I64,
                )))
            }
            "wait" => {
                self.expect_std_args(function, args, 1, expr.span)?;
                let handle = self.lower_expr(&args[0], Some(&MirTy::I64))?;
                Ok(Some(self.call_value(
                    "tess_proc_wait",
                    vec![handle],
                    MirTy::I64,
                )))
            }
            "close_stdin" => {
                self.expect_std_args(function, args, 1, expr.span)?;
                let handle = self.lower_expr(&args[0], Some(&MirTy::I64))?;
                self.call_void("tess_proc_close_stdin", vec![handle]);
                Ok(Some(self.unit_const()))
            }
            "stdin_read" => {
                self.expect_std_args(function, args, 1, expr.span)?;
                let max = self.lower_expr(&args[0], Some(&MirTy::I64))?;
                let out_slot = self.alloc_slot(MirTy::I64, "std_process_out_len".to_string());
                let out_ptr = self.emit_stack_addr(out_slot, MirTy::I64, expr.span);
                Ok(Some(self.call_value(
                    "tess_stdin_read_chunk",
                    vec![max, out_ptr],
                    MirTy::String,
                )))
            }
            "stdout_write" => {
                self.expect_std_args(function, args, 1, expr.span)?;
                let text = self.lower_expr(&args[0], Some(&MirTy::String))?;
                Ok(Some(self.call_value(
                    "tess_stdout_write_str",
                    vec![text],
                    MirTy::I64,
                )))
            }
            _ => Ok(None),
        }
    }

    // -- builtin `std::cli` calls (M23C) -----------------------------------

    /// Lower `std::cli` (`args`/`env`/`exit`). `env` returns `Option<String>`;
    /// the runtime returns a null `TessStr *` for an unset variable.
    fn lower_std_cli(
        &mut self,
        expr: &Expr,
        function: &str,
        args: &[Expr],
    ) -> Result<Option<VReg>, Diagnostic> {
        if !matches!(function, "args" | "env" | "exit") {
            return Ok(None);
        }
        match function {
            "args" => {
                self.expect_std_args(function, args, 0, expr.span)?;
                let ret = self
                    .expr_ty(expr, None)
                    .ok_or_else(|| Diagnostic::error("E4008", "unknown call result type", expr.span))?;
                let raw = self.call_value("tess_cli_args", Vec::new(), MirTy::I64);
                Ok(Some(self.bitcast(raw, MirTy::I64, ret)))
            }
            "env" => {
                self.expect_std_args(function, args, 1, expr.span)?;
                let option_ty = self
                    .expr_ty(expr, None)
                    .ok_or_else(|| Diagnostic::error("E4008", "unknown call result type", expr.span))?;
                let name = self.lower_expr(&args[0], Some(&MirTy::String))?;
                let name_ptr = self.bitcast(name, MirTy::String, MirTy::I64);
                let raw = self.call_value("tess_cli_env", vec![name_ptr], MirTy::I64);
                let zero = self.int_const(0);
                let is_none = self.temp();
                self.emit(MirInstr::Compare {
                    dst: is_none,
                    ty: MirTy::I64,
                    pred: CmpPred::Eq,
                    lhs: raw,
                    rhs: zero,
                });
                let span = expr.span;
                let value = self.build_option(&option_ty, is_none, span, move |this| {
                    Ok(this.bitcast(raw, MirTy::I64, MirTy::String))
                })?;
                Ok(Some(value))
            }
            "exit" => {
                self.expect_std_args(function, args, 1, expr.span)?;
                let code = self.lower_expr(&args[0], Some(&MirTy::I64))?;
                Ok(Some(self.call_void("tess_exit", vec![code])))
            }
            _ => Ok(None),
        }
    }

    // -- builtin `std::path` calls (M23C) ----------------------------------

    /// Lower `std::path`. Runtime functions take `TessStr *` as `Int`; the
    /// optional `extension` maps a null result to `None`.
    fn lower_std_path(
        &mut self,
        expr: &Expr,
        function: &str,
        args: &[Expr],
    ) -> Result<Option<VReg>, Diagnostic> {
        if !matches!(function, "join" | "basename" | "dirname" | "extension") {
            return Ok(None);
        }
        match function {
            "join" => {
                self.expect_std_args(function, args, 2, expr.span)?;
                let left = self.lower_expr(&args[0], Some(&MirTy::String))?;
                let right = self.lower_expr(&args[1], Some(&MirTy::String))?;
                let left = self.bitcast(left, MirTy::String, MirTy::I64);
                let right = self.bitcast(right, MirTy::String, MirTy::I64);
                let raw = self.call_value("tess_path_join", vec![left, right], MirTy::I64);
                Ok(Some(self.bitcast(raw, MirTy::I64, MirTy::String)))
            }
            "basename" | "dirname" => {
                self.expect_std_args(function, args, 1, expr.span)?;
                let value = self.lower_expr(&args[0], Some(&MirTy::String))?;
                let value = self.bitcast(value, MirTy::String, MirTy::I64);
                let symbol = if function == "basename" {
                    "tess_path_basename"
                } else {
                    "tess_path_dirname"
                };
                let raw = self.call_value(symbol, vec![value], MirTy::I64);
                Ok(Some(self.bitcast(raw, MirTy::I64, MirTy::String)))
            }
            "extension" => {
                self.expect_std_args(function, args, 1, expr.span)?;
                let option_ty = self
                    .expr_ty(expr, None)
                    .ok_or_else(|| Diagnostic::error("E4008", "unknown call result type", expr.span))?;
                let value = self.lower_expr(&args[0], Some(&MirTy::String))?;
                let value = self.bitcast(value, MirTy::String, MirTy::I64);
                let raw = self.call_value("tess_path_extension", vec![value], MirTy::I64);
                let zero = self.int_const(0);
                let is_none = self.temp();
                self.emit(MirInstr::Compare {
                    dst: is_none,
                    ty: MirTy::I64,
                    pred: CmpPred::Eq,
                    lhs: raw,
                    rhs: zero,
                });
                let span = expr.span;
                let value = self.build_option(&option_ty, is_none, span, move |this| {
                    Ok(this.bitcast(raw, MirTy::I64, MirTy::String))
                })?;
                Ok(Some(value))
            }
            _ => Ok(None),
        }
    }

    // -- builtin `std::string` calls (M23C) --------------------------------

    /// Lower byte-oriented `std::string` helpers used by the DAP/plugin
    /// tooling. Arguments and results are `TessStr *` carried as `Int`.
    /// `std::vec::{len,push,set,pop,get,contains,slice,sort}` (v0.5 M23C
    /// twenty-eighth slice): module-qualified forms of the `[T]` extension
    /// methods. The first argument is the array receiver; lowering reuses
    /// `lower_array_method` so `vec::push(xs, v)` emits exactly the same MIR as
    /// `xs.push(v)` (element hint, COW write barrier and temp order included).
    fn lower_std_vec(
        &mut self,
        expr: &Expr,
        function: &str,
        args: &[Expr],
    ) -> Result<Option<VReg>, Diagnostic> {
        if !matches!(
            function,
            "len" | "push" | "set" | "pop" | "get" | "contains" | "slice" | "sort"
        ) {
            return Ok(None);
        }
        let Some(receiver) = args.first() else {
            return Err(Diagnostic::error(
                "E4002",
                format!("`std::vec::{function}` expects an array argument"),
                expr.span,
            ));
        };
        let receiver_reg = self.lower_expr(receiver, None)?;
        let receiver_ty = self.expr_ty(receiver, None).ok_or_else(|| {
            Diagnostic::error(
                "E4008",
                format!("unknown array type for `std::vec::{function}`"),
                expr.span,
            )
        })?;
        if matches!(function, "push" | "set" | "sort") {
            self.mark_agg_array_escape(receiver);
        }
        let receiver_actual = self
            .actual_ty(receiver)
            .unwrap_or_else(|| receiver_ty.clone());
        let ret = self
            .expr_ty(expr, None)
            .ok_or_else(|| Diagnostic::error("E4008", "unknown call result type", expr.span))?;
        let fresh_receiver = self.fresh_array_shell_expr(receiver);
        let value = self.lower_array_method(
            receiver_reg,
            &receiver_actual,
            function,
            &args[1..],
            &ret,
            expr.span,
            fresh_receiver,
        )?;
        // Mirror the method-call receiver release for module-qualified
        // `std::vec` calls (v0.5 M23C 83rd/84th/85th/86th/87th/88th/89th slices); the
        // bootstrap lowers both forms through `lower_array_method`, so the
        // reference must release the same fresh temporary receiver here.
        if matches!(
            function,
            "len" | "is_empty" | "contains" | "push" | "set" | "pop" | "sort" | "slice"
        ) && self.is_array_value(&receiver_actual)
            && self.fresh_array_shell_expr(receiver)
        {
            self.release_array_temp(receiver_reg, &receiver_actual);
        } else if function == "get"
            && self.is_array_value(&receiver_actual)
            && self.fresh_array_shell_expr(receiver)
            && self.array_get_release_safe(&receiver_actual)
        {
            self.release_array_temp(receiver_reg, &receiver_actual);
        }
        Ok(Some(value))
    }

    /// `std::map` module-qualified calls (v0.5 M23C twenty-ninth slice).
    ///
    /// The map value is an opaque heap pointer (`ptr<struct<Map<K,V>>>`); the
    /// six operations lower to runtime calls. Supported keys are `Int` and
    /// `String`; supported values are `Int`, `UInt8`, `Bool`, `Float64`,
    /// `Char` and `String`. Any other combination fails closed with `E4008`
    /// before emitting MIR, so the output never carries a partial function.
    fn lower_std_map(
        &mut self,
        expr: &Expr,
        function: &str,
        args: &[Expr],
    ) -> Result<Option<VReg>, Diagnostic> {
        if !matches!(function, "new" | "insert" | "get" | "remove" | "len" | "keys") {
            return Ok(None);
        }
        let map_ty = if function == "new" {
            self.table.get(expr)
        } else {
            args.first().and_then(|arg| self.table.get(arg))
        }
        .ok_or_else(|| {
            Diagnostic::error(
                "E4008",
                format!("cannot determine the `Map` type of `std::map::{function}`"),
                expr.span,
            )
        })?;
        let Some((key_ty, value_ty)) = map_key_value(&map_ty) else {
            return Err(Diagnostic::error(
                "E4008",
                format!("`std::map::{function}` expects a `Map<K, V>` argument"),
                expr.span,
            ));
        };
        let key_mir = self.mir_ty_from_ty(key_ty).ok_or_else(|| {
            Diagnostic::error(
                "E4008",
                "cannot lower the `Map` key type to MIR",
                expr.span,
            )
        })?;
        let value_mir = self.mir_ty_from_ty(value_ty).ok_or_else(|| {
            Diagnostic::error(
                "E4008",
                "cannot lower the `Map` value type to MIR",
                expr.span,
            )
        })?;
        if !map_supported_key(&key_mir) {
            return Err(Diagnostic::error(
                "E4008",
                format!("`Map` key type `{key_mir}` is not supported by the MIR backend yet"),
                expr.span,
            ));
        }
        if !map_supported_value(&value_mir) {
            return Err(Diagnostic::error(
                "E4008",
                format!("`Map` value type `{value_mir}` is not supported by the MIR backend yet"),
                expr.span,
            ));
        }
        let map_mir = self.mir_ty_from_ty(&map_ty).ok_or_else(|| {
            Diagnostic::error(
                "E4008",
                "cannot lower the `Map` type to MIR",
                expr.span,
            )
        })?;
        match function {
            "new" => {
                if !args.is_empty() {
                    return Err(Diagnostic::error(
                        "E4002",
                        "`std::map::new` expects no arguments",
                        expr.span,
                    ));
                }
                let key_flag_value = if key_mir == MirTy::String { 1 } else { 0 };
                let key_flag = self.temp();
                self.emit(MirInstr::Const {
                    dst: key_flag,
                    ty: MirTy::I64,
                    value: Const::Int(key_flag_value),
                });
                let value_flag_value = if value_mir == MirTy::String { 1 } else { 0 };
                let value_flag = self.temp();
                self.emit(MirInstr::Const {
                    dst: value_flag,
                    ty: MirTy::I64,
                    value: Const::Int(value_flag_value),
                });
                Ok(Some(self.call_value(
                    "tess_map_new",
                    vec![key_flag, value_flag],
                    map_mir,
                )))
            }
            "insert" => {
                if args.len() != 3 {
                    return Err(Diagnostic::error(
                        "E4002",
                        "`std::map::insert` expects 3 arguments",
                        expr.span,
                    ));
                }
                let map = self.lower_expr(&args[0], Some(&map_mir))?;
                let key = self.lower_expr(&args[1], Some(&key_mir))?;
                let value = self.lower_expr(&args[2], Some(&value_mir))?;
                // `Float64` travels in an integer register because the runtime
                // slot is an `i64`; the payload bytes survive the bitcast.
                let value = if value_mir == MirTy::F64 {
                    self.bitcast(value, MirTy::F64, MirTy::I64)
                } else {
                    value
                };
                Ok(Some(self.call_void(
                    "tess_map_insert",
                    vec![map, key, value],
                )))
            }
            "get" => {
                if args.len() != 2 {
                    return Err(Diagnostic::error(
                        "E4002",
                        "`std::map::get` expects 2 arguments",
                        expr.span,
                    ));
                }
                let map = self.lower_expr(&args[0], Some(&map_mir))?;
                let key = self.lower_expr(&args[1], Some(&key_mir))?;
                let ret = self.expr_ty(expr, None).ok_or_else(|| {
                    Diagnostic::error("E4008", "unknown call result type", expr.span)
                })?;
                Ok(Some(self.call_value("tess_map_get", vec![map, key], ret)))
            }
            "remove" => {
                if args.len() != 2 {
                    return Err(Diagnostic::error(
                        "E4002",
                        "`std::map::remove` expects 2 arguments",
                        expr.span,
                    ));
                }
                let map = self.lower_expr(&args[0], Some(&map_mir))?;
                let key = self.lower_expr(&args[1], Some(&key_mir))?;
                Ok(Some(self.call_void("tess_map_remove", vec![map, key])))
            }
            "len" => {
                if args.len() != 1 {
                    return Err(Diagnostic::error(
                        "E4002",
                        "`std::map::len` expects 1 argument",
                        expr.span,
                    ));
                }
                let map = self.lower_expr(&args[0], Some(&map_mir))?;
                Ok(Some(self.call_value(
                    "tess_map_len",
                    vec![map],
                    MirTy::I64,
                )))
            }
            "keys" => {
                if args.len() != 1 {
                    return Err(Diagnostic::error(
                        "E4002",
                        "`std::map::keys` expects 1 argument",
                        expr.span,
                    ));
                }
                let map = self.lower_expr(&args[0], Some(&map_mir))?;
                let ret = self.expr_ty(expr, None).ok_or_else(|| {
                    Diagnostic::error("E4008", "unknown call result type", expr.span)
                })?;
                Ok(Some(self.call_value("tess_map_keys", vec![map], ret)))
            }
            _ => Ok(None),
        }
    }

    /// Lower `std::json::{parse, stringify}` (v0.5 M23C thirty-second slice).
    ///
    /// `parse` validates the whole document in the runtime and returns
    /// `Result<Json, Error>`; the runtime returns 0 on failure and records
    /// the message in the shared last-error buffer, so the `Err` arm is built
    /// by the shared `build_result` helper. `stringify` returns the compact
    /// re-encoded text. `Json` stays opaque (`ptr<struct<Json>>`).
    fn lower_std_json(
        &mut self,
        expr: &Expr,
        function: &str,
        args: &[Expr],
    ) -> Result<Option<VReg>, Diagnostic> {
        match function {
            "parse" => {
                if args.len() != 1 {
                    return Err(Diagnostic::error(
                        "E4002",
                        "`std::json::parse` expects 1 argument",
                        expr.span,
                    ));
                }
                let text = self.lower_expr(&args[0], Some(&MirTy::String))?;
                let (data, len) = self.string_parts(text);
                let raw = self.call_value("tess_json_parse", vec![data, len], MirTy::I64);
                let zero = self.int_const(0);
                let is_bad = self.temp();
                // `tess_json_parse` returns the document pointer (non-zero on
                // success) and 0 on failure, so the error flag is `raw == 0`.
                self.emit(MirInstr::Compare {
                    dst: is_bad,
                    ty: MirTy::I64,
                    pred: CmpPred::Eq,
                    lhs: raw,
                    rhs: zero,
                });
                let result_ty = self.expr_ty(expr, None).ok_or_else(|| {
                    Diagnostic::error("E4008", "unknown call result type", expr.span)
                })?;
                let json_ty = MirTy::ptr(MirTy::Struct("Json".to_string()));
                let ok_ty = result_ty.clone();
                Ok(Some(self.build_result(&result_ty, is_bad, expr.span, move |this| {
                    let json = this.bitcast(raw, MirTy::I64, json_ty);
                    Ok(this.make_enum(&ok_ty, 0, vec![json]))
                })?))
            }
            "stringify" => {
                if args.len() != 1 {
                    return Err(Diagnostic::error(
                        "E4002",
                        "`std::json::stringify` expects 1 argument",
                        expr.span,
                    ));
                }
                let json_ty = MirTy::ptr(MirTy::Struct("Json".to_string()));
                let value = self.lower_expr(&args[0], Some(&json_ty))?;
                Ok(Some(self.call_value(
                    "tess_json_stringify",
                    vec![value],
                    MirTy::String,
                )))
            }
            _ => Ok(None),
        }
    }

    /// Lower the built-in `Map<K, V>` methods `insert`/`get`/`remove`/`len`/
    /// `keys` (v0.5 M23C thirtieth slice). The receiver is already lowered by
    /// `lower_method_call`; the argument order and runtime symbols mirror
    /// `lower_std_map` so `m.insert(k, v)` and `map::insert(m, k, v)` differ
    /// only by the receiver position.
    fn lower_map_method(
        &mut self,
        receiver: VReg,
        receiver_ty: &MirTy,
        method: &str,
        args: &[Expr],
        ret: &MirTy,
        span: Span,
    ) -> Result<VReg, Diagnostic> {
        let Some((key_mir, value_mir)) = map_kv_mir(receiver_ty) else {
            return Err(Diagnostic::error(
                "E4008",
                format!("`Map::{method}` expects a `Map<K, V>` receiver"),
                span,
            ));
        };
        if !map_supported_key(&key_mir) {
            return Err(Diagnostic::error(
                "E4008",
                format!("`Map` key type `{key_mir}` is not supported by the MIR backend yet"),
                span,
            ));
        }
        if !map_supported_value(&value_mir) {
            return Err(Diagnostic::error(
                "E4008",
                format!("`Map` value type `{value_mir}` is not supported by the MIR backend yet"),
                span,
            ));
        }
        match method {
            "insert" => {
                if args.len() != 2 {
                    return Err(Diagnostic::error(
                        "E4002",
                        "`Map::insert` expects 2 arguments",
                        span,
                    ));
                }
                let key = self.lower_expr(&args[0], Some(&key_mir))?;
                let value = self.lower_expr(&args[1], Some(&value_mir))?;
                let value = if value_mir == MirTy::F64 {
                    self.bitcast(value, MirTy::F64, MirTy::I64)
                } else {
                    value
                };
                Ok(self.call_void("tess_map_insert", vec![receiver, key, value]))
            }
            "get" => {
                if args.len() != 1 {
                    return Err(Diagnostic::error(
                        "E4002",
                        "`Map::get` expects 1 argument",
                        span,
                    ));
                }
                let key = self.lower_expr(&args[0], Some(&key_mir))?;
                Ok(self.call_value("tess_map_get", vec![receiver, key], ret.clone()))
            }
            "remove" => {
                if args.len() != 1 {
                    return Err(Diagnostic::error(
                        "E4002",
                        "`Map::remove` expects 1 argument",
                        span,
                    ));
                }
                let key = self.lower_expr(&args[0], Some(&key_mir))?;
                Ok(self.call_void("tess_map_remove", vec![receiver, key]))
            }
            "len" => {
                if !args.is_empty() {
                    return Err(Diagnostic::error(
                        "E4002",
                        "`Map::len` expects no arguments",
                        span,
                    ));
                }
                Ok(self.call_value("tess_map_len", vec![receiver], MirTy::I64))
            }
            "keys" => {
                if !args.is_empty() {
                    return Err(Diagnostic::error(
                        "E4002",
                        "`Map::keys` expects no arguments",
                        span,
                    ));
                }
                Ok(self.call_value("tess_map_keys", vec![receiver], ret.clone()))
            }
            other => Err(Diagnostic::error(
                "E4008",
                format!("`Map::{other}` is not supported by the MIR backend yet"),
                span,
            )),
        }
    }

    fn lower_std_string(
        &mut self,
        expr: &Expr,
        function: &str,
        args: &[Expr],
    ) -> Result<Option<VReg>, Diagnostic> {
        if !matches!(function, "byte_slice" | "byte_find" | "byte_at") {
            return Ok(None);
        }
        match function {
            "byte_slice" => {
                self.expect_std_args(function, args, 3, expr.span)?;
                let text = self.lower_expr(&args[0], Some(&MirTy::String))?;
                let start = self.lower_expr(&args[1], Some(&MirTy::I64))?;
                let end = self.lower_expr(&args[2], Some(&MirTy::I64))?;
                let text = self.bitcast(text, MirTy::String, MirTy::I64);
                let raw = self.call_value(
                    "tess_str_byte_slice",
                    vec![text, start, end],
                    MirTy::I64,
                );
                Ok(Some(self.bitcast(raw, MirTy::I64, MirTy::String)))
            }
            "byte_find" => {
                self.expect_std_args(function, args, 2, expr.span)?;
                let text = self.lower_expr(&args[0], Some(&MirTy::String))?;
                let needle = self.lower_expr(&args[1], Some(&MirTy::String))?;
                let text = self.bitcast(text, MirTy::String, MirTy::I64);
                let needle = self.bitcast(needle, MirTy::String, MirTy::I64);
                Ok(Some(self.call_value(
                    "tess_str_byte_find",
                    vec![text, needle],
                    MirTy::I64,
                )))
            }
            "byte_at" => {
                self.expect_std_args(function, args, 2, expr.span)?;
                let text = self.lower_expr(&args[0], Some(&MirTy::String))?;
                let index = self.lower_expr(&args[1], Some(&MirTy::I64))?;
                let text = self.bitcast(text, MirTy::String, MirTy::I64);
                Ok(Some(self.call_value(
                    "tess_str_byte_at",
                    vec![text, index],
                    MirTy::I64,
                )))
            }
            _ => Ok(None),
        }
    }

    // -- builtin `std::io` calls (M23C) ------------------------------------

    /// Lower `std::io` (`stdin`/`stdout`/`stderr`/`read_line`/`write`/
    /// `flush`). The three handle constructors are infallible `Ok(Int)`
    /// values; `read_line` maps a null runtime buffer to `Err(last_error)`,
    /// and `write`/`flush` treat a non-zero status as failure. Runtime strings
    /// travel as `TessStr *` pointers, matching the process helpers.
    fn lower_std_io(
        &mut self,
        expr: &Expr,
        function: &str,
        args: &[Expr],
    ) -> Result<Option<VReg>, Diagnostic> {
        if !matches!(
            function,
            "read_line" | "stdin" | "stdout" | "stderr" | "write" | "flush"
        ) {
            return Ok(None);
        }
        let result_ty = self
            .expr_ty(expr, None)
            .ok_or_else(|| Diagnostic::error("E4008", "unknown call result type", expr.span))?;
        match function {
            "stdin" | "stdout" | "stderr" => {
                self.expect_std_args(function, args, 0, expr.span)?;
                let which = match function {
                    "stdout" => 1,
                    "stderr" => 2,
                    _ => 0,
                };
                let which = self.int_const(which);
                let handle =
                    self.call_value("tess_io_std_handle", vec![which], MirTy::I64);
                Ok(Some(self.make_enum(&result_ty, 0, vec![handle])))
            }
            "read_line" => {
                self.expect_std_args(function, args, 0, expr.span)?;
                let out_slot = self.alloc_slot(MirTy::I64, "std_io_line_len".to_string());
                let out_ptr = self.emit_stack_addr(out_slot, MirTy::I64, expr.span);
                let buffer = self.call_value("tess_io_read_line", vec![out_ptr], MirTy::I64);
                let zero = self.int_const(0);
                let is_null = self.temp();
                self.emit(MirInstr::Compare {
                    dst: is_null,
                    ty: MirTy::I64,
                    pred: CmpPred::Eq,
                    lhs: buffer,
                    rhs: zero,
                });
                let ok_ty = result_ty.clone();
                let span = expr.span;
                let value = self.build_result(&result_ty, is_null, span, move |this| {
                    let out_ptr = this.emit_stack_addr(out_slot, MirTy::I64, span);
                    let length = this.temp();
                    this.emit(MirInstr::Load {
                        dst: length,
                        ty: MirTy::I64,
                        ptr: out_ptr,
                    });
                    let text = this.call_value("tess_str_new", vec![buffer, length], MirTy::String);
                    this.call_void("tess_free", vec![buffer]);
                    Ok(this.make_enum(&ok_ty, 0, vec![text]))
                })?;
                Ok(Some(value))
            }
            "write" | "flush" => {
                let expected = if function == "write" { 2 } else { 1 };
                self.expect_std_args(function, args, expected, expr.span)?;
                let stream = self.lower_expr(&args[0], Some(&MirTy::I64))?;
                let mut call_args = vec![stream];
                if function == "write" {
                    let text = self.lower_expr(&args[1], Some(&MirTy::String))?;
                    call_args.push(text);
                }
                let symbol = if function == "write" {
                    "tess_io_write"
                } else {
                    "tess_io_flush"
                };
                let status = self.call_value(symbol, call_args, MirTy::I64);
                Ok(Some(self.finish_unit_result(result_ty, status, expr.span)?))
            }
            _ => Ok(None),
        }
    }

    // -- builtin `std::dynlib` calls (M23C) --------------------------------

    /// Lower a `&Module`/`&var Module` argument for the `std::dynlib`
    /// runtime. `Module` is already a heap pointer, and the runtime receives
    /// the module cell itself (`tess_dynlib_handle` dereferences it once), so
    /// the borrow yields the variable's value rather than the stack slot
    /// address. MIR refs on variables produce the slot address, which would
    /// hand the runtime a `ptr<ptr<Module>>` and crash `dlsym`; unwrap the
    /// reference here instead.
    fn lower_dynlib_module(&mut self, arg: &Expr) -> Result<VReg, Diagnostic> {
        if let ExprKind::Unary {
            op: UnaryOp::Ref { .. },
            operand,
        } = &arg.kind
        {
            return self.lower_expr(operand, None);
        }
        self.lower_expr(arg, None)
    }

    /// Lower `std::dynlib`. `Module` is an opaque 8-byte handle pointer; the
    /// runtime writes its diagnostic into the shared last-error buffer, so
    /// the generic `Result` error path still applies.
    fn lower_std_dynlib(
        &mut self,
        expr: &Expr,
        function: &str,
        args: &[Expr],
    ) -> Result<Option<VReg>, Diagnostic> {
        if !matches!(
            function,
            "open" | "close" | "abi_version" | "info" | "has_symbol" | "last_error"
        ) {
            return Ok(None);
        }
        match function {
            "open" => {
                self.expect_std_args(function, args, 1, expr.span)?;
                let result_ty = self
                    .expr_ty(expr, None)
                    .ok_or_else(|| Diagnostic::error("E4008", "unknown call result type", expr.span))?;
                let path = self.lower_expr(&args[0], Some(&MirTy::String))?;
                let path = self.bitcast(path, MirTy::String, MirTy::I64);
                let raw = self.call_value("tess_dynlib_open", vec![path], MirTy::I64);
                let zero = self.int_const(0);
                let is_bad = self.temp();
                self.emit(MirInstr::Compare {
                    dst: is_bad,
                    ty: MirTy::I64,
                    pred: CmpPred::Eq,
                    lhs: raw,
                    rhs: zero,
                });
                let span = expr.span;
                let ok_ty = result_ty.clone();
                let value = self.build_result(&result_ty, is_bad, span, move |this| {
                    let module_ty = MirTy::ptr(MirTy::Struct("Module".to_string()));
                    let module = this.bitcast(raw, MirTy::I64, module_ty);
                    Ok(this.make_enum(&ok_ty, 0, vec![module]))
                })?;
                Ok(Some(value))
            }
            "close" => {
                self.expect_std_args(function, args, 1, expr.span)?;
                let module = self.lower_dynlib_module(&args[0])?;
                Ok(Some(self.call_void("tess_dynlib_close", vec![module])))
            }
            "abi_version" => {
                self.expect_std_args(function, args, 1, expr.span)?;
                let result_ty = self
                    .expr_ty(expr, None)
                    .ok_or_else(|| Diagnostic::error("E4008", "unknown call result type", expr.span))?;
                let module = self.lower_dynlib_module(&args[0])?;
                let out_slot = self.alloc_slot(MirTy::I64, "std_dynlib_version".to_string());
                let out_ptr = self.emit_stack_addr(out_slot, MirTy::I64, expr.span);
                let status = self.call_value(
                    "tess_dynlib_abi_version",
                    vec![module, out_ptr],
                    MirTy::I64,
                );
                let zero = self.int_const(0);
                let is_bad = self.temp();
                self.emit(MirInstr::Compare {
                    dst: is_bad,
                    ty: MirTy::I64,
                    pred: CmpPred::Ne,
                    lhs: status,
                    rhs: zero,
                });
                let span = expr.span;
                let ok_ty = result_ty.clone();
                let value = self.build_result(&result_ty, is_bad, span, move |this| {
                    let out_ptr = this.emit_stack_addr(out_slot, MirTy::I64, span);
                    let version = this.temp();
                    this.emit(MirInstr::Load {
                        dst: version,
                        ty: MirTy::I64,
                        ptr: out_ptr,
                    });
                    Ok(this.make_enum(&ok_ty, 0, vec![version]))
                })?;
                Ok(Some(value))
            }
            "info" => {
                self.expect_std_args(function, args, 1, expr.span)?;
                let result_ty = self
                    .expr_ty(expr, None)
                    .ok_or_else(|| Diagnostic::error("E4008", "unknown call result type", expr.span))?;
                let module = self.lower_dynlib_module(&args[0])?;
                let raw = self.call_value("tess_dynlib_info", vec![module], MirTy::I64);
                let zero = self.int_const(0);
                let is_bad = self.temp();
                self.emit(MirInstr::Compare {
                    dst: is_bad,
                    ty: MirTy::I64,
                    pred: CmpPred::Eq,
                    lhs: raw,
                    rhs: zero,
                });
                let span = expr.span;
                let ok_ty = result_ty.clone();
                let value = self.build_result(&result_ty, is_bad, span, move |this| {
                    let text = this.bitcast(raw, MirTy::I64, MirTy::String);
                    Ok(this.make_enum(&ok_ty, 0, vec![text]))
                })?;
                Ok(Some(value))
            }
            "has_symbol" => {
                self.expect_std_args(function, args, 2, expr.span)?;
                let result_ty = self
                    .expr_ty(expr, None)
                    .ok_or_else(|| Diagnostic::error("E4008", "unknown call result type", expr.span))?;
                let module = self.lower_dynlib_module(&args[0])?;
                let name = self.lower_expr(&args[1], Some(&MirTy::String))?;
                let name = self.bitcast(name, MirTy::String, MirTy::I64);
                let status = self.call_value(
                    "tess_dynlib_has_symbol",
                    vec![module, name],
                    MirTy::I64,
                );
                let zero = self.int_const(0);
                let is_bad = self.temp();
                self.emit(MirInstr::Compare {
                    dst: is_bad,
                    ty: MirTy::I64,
                    pred: CmpPred::Lt,
                    lhs: status,
                    rhs: zero,
                });
                let span = expr.span;
                let ok_ty = result_ty.clone();
                let value = self.build_result(&result_ty, is_bad, span, move |this| {
                    let zero = this.int_const(0);
                    let found = this.temp();
                    this.emit(MirInstr::Compare {
                        dst: found,
                        ty: MirTy::I64,
                        pred: CmpPred::Ne,
                        lhs: status,
                        rhs: zero,
                    });
                    Ok(this.make_enum(&ok_ty, 0, vec![found]))
                })?;
                Ok(Some(value))
            }
            "last_error" => {
                self.expect_std_args(function, args, 1, expr.span)?;
                let module = self.lower_dynlib_module(&args[0])?;
                let raw = self.call_value("tess_dynlib_last_error", vec![module], MirTy::I64);
                Ok(Some(self.bitcast(raw, MirTy::I64, MirTy::String)))
            }
            _ => Ok(None),
        }
    }

    /// Reinterpret a 64-bit value as another 64-bit type (pointer/int/bool).
    fn bitcast(&mut self, value: VReg, from: MirTy, to: MirTy) -> VReg {
        let dst = self.temp();
        self.emit(MirInstr::Cast {
            dst,
            from,
            to,
            kind: CastKind::Bitcast,
            value,
        });
        dst
    }

    /// Build `Some(...)`/`None` with the same explicit merge-block pattern as
    /// `build_result` (MIR has no phi nodes).
    fn build_option<F>(
        &mut self,
        option_ty: &MirTy,
        is_none: VReg,
        span: Span,
        some: F,
    ) -> Result<VReg, Diagnostic>
    where
        F: FnOnce(&mut Self) -> Result<VReg, Diagnostic>,
    {
        let slot = self.alloc_slot(option_ty.clone(), "std_option".to_string());
        let some_block = self.new_block();
        let none_block = self.new_block();
        let merge_block = self.new_block();
        self.terminate(Terminator::CondBr {
            cond: is_none,
            then_block: none_block,
            else_block: some_block,
        });
        self.switch_to(some_block);
        let inner = some(self)?;
        let some_value = self.make_enum(option_ty, 0, vec![inner]);
        let addr = self.emit_stack_addr(slot, option_ty.clone(), span);
        self.emit(MirInstr::Store {
            ty: option_ty.clone(),
            ptr: addr,
            value: some_value,
        });
        self.terminate(Terminator::Goto(merge_block));
        self.switch_to(none_block);
        let none_value = self.make_enum(option_ty, 1, Vec::new());
        let addr = self.emit_stack_addr(slot, option_ty.clone(), span);
        self.emit(MirInstr::Store {
            ty: option_ty.clone(),
            ptr: addr,
            value: none_value,
        });
        self.terminate(Terminator::Goto(merge_block));
        self.switch_to(merge_block);
        let addr = self.emit_stack_addr(slot, option_ty.clone(), span);
        let dst = self.temp();
        self.emit(MirInstr::Load {
            dst,
            ty: option_ty.clone(),
            ptr: addr,
        });
        Ok(dst)
    }

    fn expect_std_args(
        &self,
        function: &str,
        args: &[Expr],
        expected: usize,
        span: Span,
    ) -> Result<(), Diagnostic> {
        if args.len() != expected {
            return Err(Diagnostic::error(
                "E4002",
                format!("`{function}` expects {expected} argument(s)"),
                span,
            ));
        }
        Ok(())
    }

    /// `tess_str_data`/`tess_str_len` pair used by the `std::fs` runtime ABI.
    fn string_parts(&mut self, value: VReg) -> (VReg, VReg) {
        let data = self.call_value(
            "tess_str_data",
            vec![value],
            MirTy::Ptr(Box::new(MirTy::U8)),
        );
        let len = self.call_value("tess_str_len", vec![value], MirTy::I64);
        (data, len)
    }

    fn int_const(&mut self, value: i64) -> VReg {
        let dst = self.temp();
        self.emit(MirInstr::Const {
            dst,
            ty: MirTy::I64,
            value: Const::Int(value),
        });
        dst
    }

    fn unit_const(&mut self) -> VReg {
        let dst = self.temp();
        self.emit(MirInstr::Const {
            dst,
            ty: MirTy::Unit,
            value: Const::Unit,
        });
        dst
    }

    fn make_enum(&mut self, ty: &MirTy, tag: u32, payload: Vec<VReg>) -> VReg {
        let dst = self.temp();
        self.emit(MirInstr::EnumNew {
            dst,
            ty: ty.clone(),
            tag,
            payload,
        });
        dst
    }

    /// `Err(Error { code: 1, message: tess_last_error() })`.
    fn construct_last_error(&mut self) -> Result<VReg, Diagnostic> {
        let pointer = self.call_value(
            "tess_last_error",
            Vec::new(),
            MirTy::Ptr(Box::new(MirTy::U8)),
        );
        let length = self.call_value("tess_cstr_len", vec![pointer], MirTy::I64);
        let message = self.call_value("tess_str_new", vec![pointer, length], MirTy::String);
        let code = self.int_const(1);
        let dst = self.temp();
        self.emit(MirInstr::StructNew {
            dst,
            ty: MirTy::Ptr(Box::new(MirTy::Struct("Error".to_string()))),
            fields: vec![code, message],
        });
        Ok(dst)
    }

    /// Build `Ok(...)`/`Err(...)` with an explicit merge block. The merge
    /// value lives in a stack slot because MIR has no phi instruction.
    fn build_result<F>(
        &mut self,
        result_ty: &MirTy,
        is_bad: VReg,
        span: Span,
        ok: F,
    ) -> Result<VReg, Diagnostic>
    where
        F: FnOnce(&mut Self) -> Result<VReg, Diagnostic>,
    {
        let slot = self.alloc_slot(result_ty.clone(), "std_result".to_string());
        let ok_block = self.new_block();
        let err_block = self.new_block();
        let merge_block = self.new_block();
        self.terminate(Terminator::CondBr {
            cond: is_bad,
            then_block: err_block,
            else_block: ok_block,
        });
        self.switch_to(ok_block);
        let ok_value = ok(self)?;
        let addr = self.emit_stack_addr(slot, result_ty.clone(), span);
        self.emit(MirInstr::Store {
            ty: result_ty.clone(),
            ptr: addr,
            value: ok_value,
        });
        self.terminate(Terminator::Goto(merge_block));
        self.switch_to(err_block);
        let error = self.construct_last_error()?;
        let err_value = self.make_enum(result_ty, 1, vec![error]);
        let addr = self.emit_stack_addr(slot, result_ty.clone(), span);
        self.emit(MirInstr::Store {
            ty: result_ty.clone(),
            ptr: addr,
            value: err_value,
        });
        self.terminate(Terminator::Goto(merge_block));
        self.switch_to(merge_block);
        let addr = self.emit_stack_addr(slot, result_ty.clone(), span);
        let dst = self.temp();
        self.emit(MirInstr::Load {
            dst,
            ty: result_ty.clone(),
            ptr: addr,
        });
        Ok(dst)
    }

    /// `Ok(())` for a runtime primitive returning 0 on success.
    fn finish_unit_result(
        &mut self,
        result_ty: MirTy,
        status: VReg,
        span: Span,
    ) -> Result<VReg, Diagnostic> {
        let zero = self.int_const(0);
        let is_bad = self.temp();
        self.emit(MirInstr::Compare {
            dst: is_bad,
            ty: MirTy::I64,
            pred: CmpPred::Ne,
            lhs: status,
            rhs: zero,
        });
        let ok_ty = result_ty.clone();
        self.build_result(&result_ty, is_bad, span, move |this| {
            let unit = this.unit_const();
            Ok(this.make_enum(&ok_ty, 0, vec![unit]))
        })
    }

    fn lower_builtin_method(
        &mut self,
        receiver: VReg,
        receiver_ty: &MirTy,
        method: &str,
        args: &[Expr],
        ret: &MirTy,
        span: Span,
        receiver_fresh: bool,
    ) -> Result<Option<VReg>, Diagnostic> {
        if matches!(receiver_ty, MirTy::String) {
            return self
                .lower_string_method(receiver, method, args, ret, span)
                .map(Some);
        }
        // Built-in `Map<K, V>` methods (v0.5 M23C thirtieth slice): the
        // receiver is the opaque heap pointer `ptr<struct<Map<k,v>>>`.
        if map_kv_mir(receiver_ty).is_some() {
            return self
                .lower_map_method(receiver, receiver_ty, method, args, ret, span)
                .map(Some);
        }
        if let MirTy::Ptr(inner) = receiver_ty {
            if matches!(inner.as_ref(), MirTy::Array(_) | MirTy::ArrayN(_, _)) {
                return self
                    .lower_array_method(
                        receiver,
                        receiver_ty,
                        method,
                        args,
                        ret,
                        span,
                        receiver_fresh,
                    )
                    .map(Some);
            }
        }
        if let MirTy::Ptr(inner) = receiver_ty {
            if let MirTy::Enum(name) = inner.as_ref() {
                let base = base_type_name(name);
                if base == "Option" || base == "Result" {
                    return self
                        .lower_option_method(receiver, method, args, ret, base, span)
                        .map(Some);
                }
            }
        }
        if method == "to_string" && args.is_empty() {
            if receiver_ty.is_integer()
                || receiver_ty.is_float()
                || matches!(receiver_ty, MirTy::Bool | MirTy::Char)
            {
                return Ok(Some(self.lower_to_string(receiver, receiver_ty)?));
            }
        }
        Ok(None)
    }

    fn lower_to_string(&mut self, receiver: VReg, ty: &MirTy) -> Result<VReg, Diagnostic> {
        let symbol = match ty {
            ty if ty.is_integer() => "tess_i64_to_str",
            MirTy::Bool => "tess_bool_to_str",
            MirTy::F32 => "tess_f32_to_str",
            MirTy::F64 => "tess_f64_to_str",
            MirTy::Char => "tess_char_to_str",
            other => {
                return Err(Diagnostic::error(
                    "E4008",
                    format!("`to_string` is not supported for `{other}`"),
                    Span::default(),
                ))
            }
        };
        let value = if ty.is_integer() && *ty != MirTy::I64 {
            let dst = self.temp();
            self.emit(MirInstr::Cast {
                dst,
                kind: if ty.is_signed() {
                    CastKind::SExt
                } else {
                    CastKind::ZExt
                },
                from: ty.clone(),
                to: MirTy::I64,
                value: receiver,
            });
            dst
        } else {
            receiver
        };
        Ok(self.call_value(symbol, vec![value], MirTy::String))
    }

    fn lower_string_method(
        &mut self,
        receiver: VReg,
        method: &str,
        args: &[Expr],
        ret: &MirTy,
        span: Span,
    ) -> Result<VReg, Diagnostic> {
        match method {
            "len" if args.is_empty() => {
                Ok(self.call_value("tess_str_len", vec![receiver], ret.clone()))
            }
            "trim" | "to_upper" | "to_lower" if args.is_empty() => {
                let symbol = match method {
                    "trim" => "tess_str_trim",
                    "to_upper" => "tess_str_to_upper",
                    _ => "tess_str_to_lower",
                };
                Ok(self.call_value(symbol, vec![receiver], MirTy::String))
            }
            "to_string" if args.is_empty() => Ok(receiver),
            "contains" | "starts_with" | "ends_with" if args.len() == 1 => {
                let needle = self.lower_expr(&args[0], Some(&MirTy::String))?;
                let symbol = match method {
                    "contains" => "tess_str_contains",
                    "starts_with" => "tess_str_starts_with",
                    _ => "tess_str_ends_with",
                };
                Ok(self.call_value(symbol, vec![receiver, needle], ret.clone()))
            }
            "split" if args.len() == 1 => {
                let separator = self.lower_expr(&args[0], Some(&MirTy::String))?;
                Ok(self.call_value("tess_str_split", vec![receiver, separator], ret.clone()))
            }
            "chars" if args.is_empty() => {
                Ok(self.call_value("tess_str_chars", vec![receiver], ret.clone()))
            }
            "parse_int" if args.is_empty() => {
                // Runtime helper writes the parsed value through an out
                // pointer and returns 1 on success (M23A bootstrap sources).
                let out_slot = self.alloc_slot(MirTy::I64, "parse_int.out".to_string());
                let out_address = self.emit_stack_addr(out_slot, MirTy::I64, span);
                let ok = self.call_value(
                    "tess_str_parse_int",
                    vec![receiver, out_address],
                    MirTy::I32,
                );
                let zero = self.temp();
                self.emit(MirInstr::Const {
                    dst: zero,
                    ty: MirTy::I32,
                    value: Const::Int(0),
                });
                let is_ok = self.temp();
                self.emit(MirInstr::Compare {
                    dst: is_ok,
                    ty: MirTy::I32,
                    pred: CmpPred::Ne,
                    lhs: ok,
                    rhs: zero,
                });
                let value_slot = self.alloc_slot(ret.clone(), "parse_int".to_string());
                let ok_block = self.new_block();
                let none_block = self.new_block();
                let join = self.new_block();
                self.terminate(Terminator::CondBr {
                    cond: is_ok,
                    then_block: ok_block,
                    else_block: none_block,
                });
                self.switch_to(ok_block);
                let address = self.emit_stack_addr(out_slot, MirTy::I64, span);
                let value = self.temp();
                self.emit(MirInstr::Load {
                    dst: value,
                    ty: MirTy::I64,
                    ptr: address,
                });
                let some = self.make_enum(ret, 0, vec![value]);
                let address = self.emit_stack_addr(value_slot, ret.clone(), span);
                self.emit(MirInstr::Store {
                    ty: ret.clone(),
                    ptr: address,
                    value: some,
                });
                self.terminate(Terminator::Goto(join));
                self.switch_to(none_block);
                let none = self.make_enum(ret, 1, Vec::new());
                let address = self.emit_stack_addr(value_slot, ret.clone(), span);
                self.emit(MirInstr::Store {
                    ty: ret.clone(),
                    ptr: address,
                    value: none,
                });
                self.terminate(Terminator::Goto(join));
                self.switch_to(join);
                let address = self.emit_stack_addr(value_slot, ret.clone(), span);
                let dst = self.temp();
                self.emit(MirInstr::Load {
                    dst,
                    ty: ret.clone(),
                    ptr: address,
                });
                Ok(dst)
            }
            _ => Err(Diagnostic::error(
                "E4008",
                format!("String method `{method}` is not supported by the MIR backend yet"),
                span,
            )),
        }
    }

    fn lower_array_method(
        &mut self,
        receiver: VReg,
        receiver_ty: &MirTy,
        method: &str,
        args: &[Expr],
        ret: &MirTy,
        span: Span,
        receiver_fresh: bool,
    ) -> Result<VReg, Diagnostic> {
        let elem = array_element_ty(receiver_ty)
            .ok_or_else(|| Diagnostic::error("E4008", "invalid array receiver", span))?;
        match method {
            "len" if args.is_empty() => {
                let dst = self.temp();
                self.emit(MirInstr::ArrayLen {
                    dst,
                    ty: MirTy::I64,
                    array: receiver,
                });
                Ok(dst)
            }
            "is_empty" if args.is_empty() => {
                let len = self.temp();
                self.emit(MirInstr::ArrayLen {
                    dst: len,
                    ty: MirTy::I64,
                    array: receiver,
                });
                let zero = self.temp();
                self.emit(MirInstr::Const {
                    dst: zero,
                    ty: MirTy::I64,
                    value: Const::Int(0),
                });
                let dst = self.temp();
                self.emit(MirInstr::Compare {
                    dst,
                    ty: MirTy::I64,
                    pred: CmpPred::Eq,
                    lhs: len,
                    rhs: zero,
                });
                Ok(dst)
            }
            "push" if args.len() == 1 => {
                let value = self.lower_expr(&args[0], Some(&elem))?;
                self.mark_object_arg_escape(&args[0]);
                self.mark_array_escape(&args[0]);
                let owned = self.element_owned(&args[0], &elem);
                let value = self.store_carried_value(value, &elem, owned);
                self.ensure_unique_array(receiver, &elem);
                let kind = self.elem_kind_reg(&elem);
                Ok(self.call_void(
                    "tess_mir_array_push",
                    vec![receiver, value, kind],
                ))
            }
            "set" if args.len() == 2 => {
                let index = self.lower_expr(&args[0], Some(&MirTy::I64))?;
                let value = self.lower_expr(&args[1], Some(&elem))?;
                self.mark_object_arg_escape(&args[1]);
                self.mark_array_escape(&args[1]);
                let owned = self.element_owned(&args[1], &elem);
                let value = self.store_carried_value(value, &elem, owned);
                self.ensure_unique_array(receiver, &elem);
                self.emit(MirInstr::ArraySet {
                    ty: elem.clone(),
                    array: receiver,
                    index,
                    value,
                });
                let dst = self.temp();
                self.emit(MirInstr::Const {
                    dst,
                    ty: MirTy::Unit,
                    value: Const::Unit,
                });
                Ok(dst)
            }
            "pop" if args.is_empty() => {
                // `pop` returns `Option<T>`; the runtime helper removes and
                // returns the last 8-byte element (M23A bootstrap sources).
                let slot = self.alloc_slot(ret.clone(), "pop".to_string());
                let len = self.temp();
                self.emit(MirInstr::ArrayLen {
                    dst: len,
                    ty: MirTy::I64,
                    array: receiver,
                });
                let zero = self.temp();
                self.emit(MirInstr::Const {
                    dst: zero,
                    ty: MirTy::I64,
                    value: Const::Int(0),
                });
                let has = self.temp();
                self.emit(MirInstr::Compare {
                    dst: has,
                    ty: MirTy::I64,
                    pred: CmpPred::Gt,
                    lhs: len,
                    rhs: zero,
                });
                let ok_block = self.new_block();
                let empty_block = self.new_block();
                let join = self.new_block();
                self.terminate(Terminator::CondBr {
                    cond: has,
                    then_block: ok_block,
                    else_block: empty_block,
                });
                self.switch_to(ok_block);
                let value = self.call_value(
                    "tess_mir_array_pop",
                    vec![receiver],
                    elem.clone(),
                );
                let some = self.make_enum(ret, 0, vec![value]);
                let address = self.emit_stack_addr(slot, ret.clone(), span);
                self.emit(MirInstr::Store {
                    ty: ret.clone(),
                    ptr: address,
                    value: some,
                });
                self.terminate(Terminator::Goto(join));
                self.switch_to(empty_block);
                let none = self.make_enum(ret, 1, Vec::new());
                let address = self.emit_stack_addr(slot, ret.clone(), span);
                self.emit(MirInstr::Store {
                    ty: ret.clone(),
                    ptr: address,
                    value: none,
                });
                self.terminate(Terminator::Goto(join));
                self.switch_to(join);
                let address = self.emit_stack_addr(slot, ret.clone(), span);
                let dst = self.temp();
                self.emit(MirInstr::Load {
                    dst,
                    ty: ret.clone(),
                    ptr: address,
                });
                Ok(dst)
            }
            "get" if args.len() == 1 => {
                // `get` is safe indexing: negative or out-of-range indexes
                // yield `None` instead of panicking. The block/temp order is
                // mirrored by `compiler-tess/src/110_lower.tess` (M23C
                // twenty-third slice).
                let index = self.lower_expr(&args[0], Some(&MirTy::I64))?;
                let slot = self.alloc_slot(ret.clone(), "get".to_string());
                let len = self.temp();
                self.emit(MirInstr::ArrayLen {
                    dst: len,
                    ty: MirTy::I64,
                    array: receiver,
                });
                let zero = self.temp();
                self.emit(MirInstr::Const {
                    dst: zero,
                    ty: MirTy::I64,
                    value: Const::Int(0),
                });
                let nonneg = self.temp();
                self.emit(MirInstr::Compare {
                    dst: nonneg,
                    ty: MirTy::I64,
                    pred: CmpPred::Ge,
                    lhs: index,
                    rhs: zero,
                });
                let probe_block = self.new_block();
                let ok_block = self.new_block();
                let empty_block = self.new_block();
                let join = self.new_block();
                self.terminate(Terminator::CondBr {
                    cond: nonneg,
                    then_block: probe_block,
                    else_block: empty_block,
                });
                self.switch_to(probe_block);
                let in_range = self.temp();
                self.emit(MirInstr::Compare {
                    dst: in_range,
                    ty: MirTy::I64,
                    pred: CmpPred::Lt,
                    lhs: index,
                    rhs: len,
                });
                self.terminate(Terminator::CondBr {
                    cond: in_range,
                    then_block: ok_block,
                    else_block: empty_block,
                });
                self.switch_to(ok_block);
                let value = self.temp();
                self.emit(MirInstr::ArrayGet {
                    dst: value,
                    ty: elem.clone(),
                    array: receiver,
                    index,
                });
                // Releasing a fresh temporary `Map`-element receiver releases
                // the element maps held by the buffer, so the extracted payload
                // retains its map first (v0.5 M23C 86th slice). Map-carrying
                // aggregate elements likewise retain their carried maps/array
                // references first (v0.5 M23C 87th slice); nested array
                // elements clone the extracted inner shell first (v0.5 M23C
                // 88th slice). The `Option` payload then owns live references
                // even after the receiver shell/buffer is released.
                let value = if receiver_fresh
                    && (self.is_map_value(&elem)
                        || self.value_carries_map(&elem)
                        || self.is_array_value(&elem))
                {
                    self.borrow_carried_value(value, &elem)
                } else {
                    value
                };
                let some = self.make_enum(ret, 0, vec![value]);
                let address = self.emit_stack_addr(slot, ret.clone(), span);
                self.emit(MirInstr::Store {
                    ty: ret.clone(),
                    ptr: address,
                    value: some,
                });
                self.terminate(Terminator::Goto(join));
                self.switch_to(empty_block);
                let none = self.make_enum(ret, 1, Vec::new());
                let address = self.emit_stack_addr(slot, ret.clone(), span);
                self.emit(MirInstr::Store {
                    ty: ret.clone(),
                    ptr: address,
                    value: none,
                });
                self.terminate(Terminator::Goto(join));
                self.switch_to(join);
                let address = self.emit_stack_addr(slot, ret.clone(), span);
                let dst = self.temp();
                self.emit(MirInstr::Load {
                    dst,
                    ty: ret.clone(),
                    ptr: address,
                });
                Ok(dst)
            }
            "sort" if args.is_empty() => {
                let kind = match &elem {
                    MirTy::String => 2,
                    MirTy::Bool => 1,
                    ty if ty.is_integer() && !ty.is_signed() => 1,
                    _ => 0,
                };
                let size = self.temp();
                self.emit(MirInstr::Const {
                    dst: size,
                    ty: MirTy::I64,
                    value: Const::Int(8),
                });
                let kind_reg = self.temp();
                self.emit(MirInstr::Const {
                    dst: kind_reg,
                    ty: MirTy::I64,
                    value: Const::Int(kind),
                });
                self.ensure_unique_array(receiver, &elem);
                Ok(self.call_void(
                    "tess_array_sort",
                    vec![receiver, size, kind_reg],
                ))
            }
            "contains" if args.len() == 1 => {
                let value = self.lower_expr(&args[0], Some(&elem))?;
                let (symbol, mut call_args) = match &elem {
                    MirTy::String => ("tess_array_contains_str", vec![receiver, value]),
                    ty if ty.is_float() => {
                        let bits = self.temp();
                        self.emit(MirInstr::Cast {
                            dst: bits,
                            kind: CastKind::Bitcast,
                            from: ty.clone(),
                            to: MirTy::I64,
                            value,
                        });
                        ("tess_array_contains_int", vec![receiver, bits])
                    }
                    ty if ty.is_integer() || matches!(ty, MirTy::Bool | MirTy::Char) => {
                        ("tess_array_contains_int", vec![receiver, value])
                    }
                    _ => ("tess_array_contains_ptr", vec![receiver, value]),
                };
                if symbol == "tess_array_contains_int" {
                    let eight = self.temp();
                    self.emit(MirInstr::Const {
                        dst: eight,
                        ty: MirTy::I64,
                        value: Const::Int(8),
                    });
                    call_args.push(eight);
                }
                Ok(self.call_value(symbol, call_args, ret.clone()))
            }
            "slice" if args.len() == 2 => {
                let start = self.lower_expr(&args[0], Some(&MirTy::I64))?;
                let end = self.lower_expr(&args[1], Some(&MirTy::I64))?;
                let eight = self.temp();
                self.emit(MirInstr::Const {
                    dst: eight,
                    ty: MirTy::I64,
                    value: Const::Int(8),
                });
                let kind = self.temp();
                let elem_kind = self.array_elem_kind(&elem);
                self.emit(MirInstr::Const {
                    dst: kind,
                    ty: MirTy::I64,
                    value: Const::Int(elem_kind),
                });
                Ok(self.call_value(
                    "tess_array_slice",
                    vec![receiver, start, end, eight, kind],
                    ret.clone(),
                ))
            }
            _ => Err(Diagnostic::error(
                "E4008",
                format!("array method `{method}` is not supported by the MIR backend yet"),
                span,
            )),
        }
    }

    fn lower_option_method(
        &mut self,
        receiver: VReg,
        method: &str,
        args: &[Expr],
        ret: &MirTy,
        base: &str,
        span: Span,
    ) -> Result<VReg, Diagnostic> {
        let tag_is = |this: &mut Self, expected: i64| {
            let tag = this.temp();
            this.emit(MirInstr::EnumTag {
                dst: tag,
                ty: MirTy::I64,
                value: receiver,
            });
            let constant = this.temp();
            this.emit(MirInstr::Const {
                dst: constant,
                ty: MirTy::I64,
                value: Const::Int(expected),
            });
            let dst = this.temp();
            this.emit(MirInstr::Compare {
                dst,
                ty: MirTy::I64,
                pred: CmpPred::Eq,
                lhs: tag,
                rhs: constant,
            });
            dst
        };
        match (base, method) {
            ("Option", "is_some") if args.is_empty() => Ok(tag_is(self, 0)),
            ("Option", "is_none") if args.is_empty() => Ok(tag_is(self, 1)),
            ("Result", "is_ok") if args.is_empty() => Ok(tag_is(self, 0)),
            ("Result", "is_err") if args.is_empty() => Ok(tag_is(self, 1)),
            (_, "unwrap") if args.is_empty() => {
                let slot = self.alloc_slot(ret.clone(), "unwrap".to_string());
                let tag = self.temp();
                self.emit(MirInstr::EnumTag {
                    dst: tag,
                    ty: MirTy::I64,
                    value: receiver,
                });
                let zero = self.temp();
                self.emit(MirInstr::Const {
                    dst: zero,
                    ty: MirTy::I64,
                    value: Const::Int(0),
                });
                let ok = self.temp();
                self.emit(MirInstr::Compare {
                    dst: ok,
                    ty: MirTy::I64,
                    pred: CmpPred::Eq,
                    lhs: tag,
                    rhs: zero,
                });
                let ok_block = self.new_block();
                let fail_block = self.new_block();
                let join = self.new_block();
                self.terminate(Terminator::CondBr {
                    cond: ok,
                    then_block: ok_block,
                    else_block: fail_block,
                });
                self.switch_to(fail_block);
                let message = self.string_const("called `unwrap` on an empty value");
                self.emit(MirInstr::Call {
                    dst: None,
                    symbol: "tess_panic".to_string(),
                    args: vec![message],
                    ret: MirTy::Unit,
                });
                self.terminate(Terminator::Unreachable);
                self.switch_to(ok_block);
                let payload = self.temp();
                self.emit(MirInstr::EnumPayload {
                    dst: payload,
                    ty: ret.clone(),
                    value: receiver,
                    index: 0,
                });
                let address = self.emit_stack_addr(slot, ret.clone(), span);
                self.emit(MirInstr::Store {
                    ty: ret.clone(),
                    ptr: address,
                    value: payload,
                });
                self.terminate(Terminator::Goto(join));
                self.switch_to(join);
                let address = self.emit_stack_addr(slot, ret.clone(), span);
                let value = self.temp();
                self.emit(MirInstr::Load {
                    dst: value,
                    ty: ret.clone(),
                    ptr: address,
                });
                Ok(value)
            }
            ("Result", "unwrap_err") if args.is_empty() => {
                let slot = self.alloc_slot(ret.clone(), "unwrap_err".to_string());
                let tag = self.temp();
                self.emit(MirInstr::EnumTag {
                    dst: tag,
                    ty: MirTy::I64,
                    value: receiver,
                });
                let one = self.temp();
                self.emit(MirInstr::Const {
                    dst: one,
                    ty: MirTy::I64,
                    value: Const::Int(1),
                });
                let is_err = self.temp();
                self.emit(MirInstr::Compare {
                    dst: is_err,
                    ty: MirTy::I64,
                    pred: CmpPred::Eq,
                    lhs: tag,
                    rhs: one,
                });
                let ok_block = self.new_block();
                let fail_block = self.new_block();
                let join = self.new_block();
                self.terminate(Terminator::CondBr {
                    cond: is_err,
                    then_block: ok_block,
                    else_block: fail_block,
                });
                self.switch_to(fail_block);
                let message = self.string_const("called `unwrap_err` on an `Ok` value");
                self.emit(MirInstr::Call {
                    dst: None,
                    symbol: "tess_panic".to_string(),
                    args: vec![message],
                    ret: MirTy::Unit,
                });
                self.terminate(Terminator::Unreachable);
                self.switch_to(ok_block);
                let payload = self.temp();
                self.emit(MirInstr::EnumPayload {
                    dst: payload,
                    ty: ret.clone(),
                    value: receiver,
                    index: 0,
                });
                let address = self.emit_stack_addr(slot, ret.clone(), span);
                self.emit(MirInstr::Store {
                    ty: ret.clone(),
                    ptr: address,
                    value: payload,
                });
                self.terminate(Terminator::Goto(join));
                self.switch_to(join);
                let address = self.emit_stack_addr(slot, ret.clone(), span);
                let value = self.temp();
                self.emit(MirInstr::Load {
                    dst: value,
                    ty: ret.clone(),
                    ptr: address,
                });
                Ok(value)
            }
            _ => Err(Diagnostic::error(
                "E4008",
                format!("`{base}` method `{method}` is not supported by the MIR backend yet"),
                span,
            )),
        }
    }

    fn lower_field(
        &mut self,
        expr: &Expr,
        receiver: &Expr,
        field_name: &str,
    ) -> Result<VReg, Diagnostic> {
        let saved_suppress = self.suppress_nested_escape;
        self.suppress_nested_escape = true;
        let base_result = self.lower_expr(receiver, None);
        self.suppress_nested_escape = saved_suppress;
        let mut base = base_result?;
        let mut base_ty = self
            .actual_ty(receiver)
            .ok_or_else(|| Diagnostic::error("E4008", "unknown field receiver type", expr.span))?;
        // See `lower_place`: a `&Struct` receiver is the address of a slot
        // holding the heap pointer, so load once before the field read.
        if let MirTy::Ptr(inner) = &base_ty {
            if matches!(inner.as_ref(), MirTy::Ptr(inner2) if matches!(inner2.as_ref(), MirTy::Struct(_)))
            {
                let loaded = self.temp();
                self.emit(MirInstr::Load {
                    dst: loaded,
                    ty: (**inner).clone(),
                    ptr: base,
                });
                base = loaded;
                base_ty = (**inner).clone();
            }
        }
        let MirTy::Ptr(inner) = &base_ty else {
            return Err(Diagnostic::error(
                "E4008",
                "field access requires a struct receiver",
                expr.span,
            ));
        };
        let MirTy::Struct(type_name) = inner.as_ref() else {
            return Err(Diagnostic::error(
                "E4008",
                "field access requires a struct receiver",
                expr.span,
            ));
        };
        // Prelude/runtime records are opaque to the source-level struct table:
        // `Error` is `{i64 code, TessStr *message}` (M22H) and `Output` is
        // `{i64 code, TessStr *stdout, TessStr *stderr}` (M22P), matching
        // `TessProcessResult` in `runtime/core/process.tess`.
        let (offset, opaque_ty) = match (type_name.as_str(), field_name) {
            ("Error", "code") => (0, Some(MirTy::I64)),
            ("Error", "message") => (8, Some(MirTy::String)),
            ("Output", "code") => (0, Some(MirTy::I64)),
            ("Output", "stdout") => (8, Some(MirTy::String)),
            ("Output", "stderr") => (16, Some(MirTy::String)),
            _ => (0, None),
        };
        if let Some(field_ty) = opaque_ty {
            let dst = self.temp();
            self.emit(MirInstr::FieldGet {
                dst,
                ty: field_ty,
                base,
                offset,
            });
            return Ok(dst);
        }
        let offset = self
            .decls
            .field_offset(type_name, field_name)
            .ok_or_else(|| {
                Diagnostic::error(
                    "E4008",
                    format!("unknown field `{field_name}` on `{type_name}`"),
                    expr.span,
                )
            })?;
        let subst = self.field_subst_name(type_name);
        let field_ty = self
            .decls
            .field_type(type_name, field_name)
            .map(|ty| self.resolve_type_expr_subst(ty, &subst))
            .transpose()
            .map_err(|message| Diagnostic::error("E4008", message, expr.span))?
            .unwrap_or_else(|| self.expr_ty(expr, None).unwrap_or(MirTy::I64));
        // Reading an object-valued field can alias a nested object owned by
        // the root binding; drop only that field's slot subtree so sibling
        // subtrees still release (v0.5 M23C 49th/55th slices).
        if self.is_object_value(&field_ty) {
            self.mark_nested_escape(expr);
        }
        let dst = self.temp();
        self.emit(MirInstr::FieldGet {
            dst,
            ty: field_ty,
            base,
            offset,
        });
        Ok(dst)
    }

    fn lower_index(
        &mut self,
        expr: &Expr,
        target: &Expr,
        index: &Expr,
    ) -> Result<VReg, Diagnostic> {
        let mut array = self.lower_expr(target, None)?;
        let index = self.lower_expr(index, Some(&MirTy::I64))?;
        let mut array_ty = self
            .actual_ty(target)
            .ok_or_else(|| Diagnostic::error("E4008", "unknown indexed value type", expr.span))?;
        // `&[T]` / `&var [T]` are pointers to an array pointer; load once so
        // indexing reaches the `{len, data}` shell (M23A bootstrap sources).
        if array_element_ty(&array_ty).is_none() {
            if let MirTy::Ptr(inner) = &array_ty {
                if let MirTy::Ptr(boxed) = inner.as_ref() {
                    if matches!(boxed.as_ref(), MirTy::Array(_) | MirTy::ArrayN(_, _)) {
                        let loaded = self.temp();
                        self.emit(MirInstr::Load {
                            dst: loaded,
                            ty: (**inner).clone(),
                            ptr: array,
                        });
                        array = loaded;
                        array_ty = (**inner).clone();
                    }
                }
            }
        }
        let elem = array_element_ty(&array_ty)
            .ok_or_else(|| Diagnostic::error("E4008", "indexing requires an array", expr.span))?;
        let dst = self.temp();
        self.emit(MirInstr::ArrayGet {
            dst,
            ty: elem,
            array,
            index,
        });
        Ok(dst)
    }

    fn lower_unary(
        &mut self,
        expr: &Expr,
        op: UnaryOp,
        operand: &Expr,
    ) -> Result<VReg, Diagnostic> {
        match op {
            UnaryOp::Pos => self.lower_expr(operand, None),
            UnaryOp::Ref { .. } => match &operand.kind {
                ExprKind::Path(_) => {
                    // Borrowing a root binding lets the callee hand back any
                    // nested field alias; keep the whole nested tree leaked
                    // while the root block still releases (v0.5 M23C 57th
                    // slice).
                    self.mark_nested_escape(operand);
                    let (address, _) = self.lower_place(operand)?;
                    Ok(address)
                }
                ExprKind::Field { .. } => {
                    // Taking the address of a field aliases its nested object;
                    // drop only that field's slot subtree and keep siblings
                    // releasable (v0.5 M23C 53rd/55th slices).
                    self.mark_nested_escape(operand);
                    let (address, _) = self.lower_place(operand)?;
                    Ok(address)
                }
                _ => Err(Diagnostic::error(
                    "E4008",
                    "MIR lowering only supports `&` on variables and fields",
                    expr.span,
                )),
            },
            UnaryOp::Neg | UnaryOp::Not | UnaryOp::BitNot => {
                let ty = self.expr_ty(expr, None).ok_or_else(|| {
                    Diagnostic::error("E4008", "unknown unary result type", expr.span)
                })?;
                match op {
                    UnaryOp::Neg if !ty.is_numeric() => {
                        return Err(Diagnostic::error(
                            "E4008",
                            format!("unary `-` requires a numeric operand, found `{ty}`"),
                            expr.span,
                        ))
                    }
                    UnaryOp::BitNot if !ty.is_integer() => {
                        return Err(Diagnostic::error(
                            "E4008",
                            format!("unary `~` requires an integer operand, found `{ty}`"),
                            expr.span,
                        ))
                    }
                    UnaryOp::Not if ty != MirTy::Bool => {
                        return Err(Diagnostic::error(
                            "E4008",
                            format!("unary `!` requires `Bool`, found `{ty}`"),
                            expr.span,
                        ))
                    }
                    _ => {}
                }
                let value = self.lower_expr(operand, Some(&ty))?;
                let op = match op {
                    UnaryOp::Neg => UnOp::Neg,
                    UnaryOp::Not => UnOp::Not,
                    UnaryOp::BitNot => UnOp::BitNot,
                    UnaryOp::Pos => unreachable!(),
                    UnaryOp::Ref { .. } => unreachable!(),
                };
                let dst = self.temp();
                self.emit(MirInstr::Unary { dst, ty, op, value });
                Ok(dst)
            }
        }
    }

    fn lower_binary(
        &mut self,
        expr: &Expr,
        left: &Expr,
        op: BinaryOp,
        right: &Expr,
    ) -> Result<VReg, Diagnostic> {
        let operand_ty = self
            .expr_ty(left, None)
            .or_else(|| self.expr_ty(right, None))
            .ok_or_else(|| Diagnostic::error("E4008", "unknown binary operand type", expr.span))?;

        // String concatenation and comparison are runtime operations, not
        // machine arithmetic.
        if operand_ty == MirTy::String {
            let lhs = self.lower_expr(left, Some(&operand_ty))?;
            let rhs = self.lower_expr(right, Some(&operand_ty))?;
            let left_fresh = self.allocates_string(left);
            let right_fresh = self.allocates_string(right);
            return match op {
                BinaryOp::Add => {
                    let dst = self.temp();
                    self.emit(MirInstr::Call {
                        dst: Some(dst),
                        symbol: "tess_str_concat".to_string(),
                        args: vec![lhs, rhs],
                        ret: MirTy::String,
                    });
                    // `tess_str_concat` copies both operands, so freshly
                    // allocated operands can be released immediately (v0.6.16).
                    if left_fresh {
                        self.emit_string_release_value(lhs);
                    }
                    if right_fresh {
                        self.emit_string_release_value(rhs);
                    }
                    Ok(dst)
                }
                BinaryOp::Eq
                | BinaryOp::Ne
                | BinaryOp::Lt
                | BinaryOp::Le
                | BinaryOp::Gt
                | BinaryOp::Ge => {
                    let predicate = match op {
                        BinaryOp::Eq => CmpPred::Eq,
                        BinaryOp::Ne => CmpPred::Ne,
                        BinaryOp::Lt => CmpPred::Lt,
                        BinaryOp::Le => CmpPred::Le,
                        BinaryOp::Gt => CmpPred::Gt,
                        BinaryOp::Ge => CmpPred::Ge,
                        _ => unreachable!(),
                    };
                    let ordering = self.temp();
                    self.emit(MirInstr::Call {
                        dst: Some(ordering),
                        symbol: "tess_str_cmp".to_string(),
                        args: vec![lhs, rhs],
                        ret: MirTy::I64,
                    });
                    if left_fresh {
                        self.emit_string_release_value(lhs);
                    }
                    if right_fresh {
                        self.emit_string_release_value(rhs);
                    }
                    let zero = self.temp();
                    self.emit(MirInstr::Const {
                        dst: zero,
                        ty: MirTy::I64,
                        value: Const::Int(0),
                    });
                    let dst = self.temp();
                    self.emit(MirInstr::Compare {
                        dst,
                        ty: MirTy::I64,
                        pred: predicate,
                        lhs: ordering,
                        rhs: zero,
                    });
                    Ok(dst)
                }
                _ => Err(Diagnostic::error(
                    "E4008",
                    format!("unsupported String operator `{op:?}` in MIR lowering"),
                    expr.span,
                )),
            };
        }

        if !operand_ty.is_numeric() && !matches!(operand_ty, MirTy::Bool | MirTy::Char) {
            return Err(Diagnostic::error(
                "E4008",
                format!("unsupported binary operand type `{operand_ty}` in MIR lowering"),
                expr.span,
            ));
        }
        if matches!(
            op,
            BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor | BinaryOp::Shl | BinaryOp::Shr
        ) && !operand_ty.is_integer()
        {
            return Err(Diagnostic::error(
                "E4008",
                "bitwise operators require integer operands in MIR lowering",
                expr.span,
            ));
        }

        let lhs = self.lower_expr(left, Some(&operand_ty))?;
        // `&&`/`||` must not evaluate the right operand unless the left one
        // falls through: lower the left side first, branch, and only then
        // emit the right-side instructions into the conditional block. (This
        // matters for side effects and for bounds checks such as
        // `j >= 0 && out[j] ...`.)
        if matches!(op, BinaryOp::And | BinaryOp::Or) {
            // The result lives in a stack slot so that both predecessors can
            // define it without violating SSA.
            let slot = self.alloc_slot(MirTy::Bool, "short_circuit".to_string());
            let addr = self.emit_stack_addr(slot, MirTy::Bool, expr.span);
            self.emit(MirInstr::Store {
                ty: MirTy::Bool,
                ptr: addr,
                value: lhs,
            });
            let join = self.new_block();
            let rhs_block = self.new_block();
            if op == BinaryOp::And {
                self.terminate(Terminator::CondBr {
                    cond: lhs,
                    then_block: rhs_block,
                    else_block: join,
                });
            } else {
                self.terminate(Terminator::CondBr {
                    cond: lhs,
                    then_block: join,
                    else_block: rhs_block,
                });
            }
            self.switch_to(rhs_block);
            let value = self.lower_expr(right, Some(&MirTy::Bool))?;
            let addr = self.emit_stack_addr(slot, MirTy::Bool, expr.span);
            self.emit(MirInstr::Store {
                ty: MirTy::Bool,
                ptr: addr,
                value,
            });
            self.terminate(Terminator::Goto(join));
            self.switch_to(join);
            let addr = self.emit_stack_addr(slot, MirTy::Bool, expr.span);
            let dst = self.temp();
            self.emit(MirInstr::Load {
                dst,
                ty: MirTy::Bool,
                ptr: addr,
            });
            return Ok(dst);
        }
        let rhs = self.lower_expr(right, Some(&operand_ty))?;
        match op {
            BinaryOp::And | BinaryOp::Or => unreachable!(),
            BinaryOp::Eq
            | BinaryOp::Ne
            | BinaryOp::Lt
            | BinaryOp::Le
            | BinaryOp::Gt
            | BinaryOp::Ge => {
                let pred = match op {
                    BinaryOp::Eq => CmpPred::Eq,
                    BinaryOp::Ne => CmpPred::Ne,
                    BinaryOp::Lt => CmpPred::Lt,
                    BinaryOp::Le => CmpPred::Le,
                    BinaryOp::Gt => CmpPred::Gt,
                    BinaryOp::Ge => CmpPred::Ge,
                    _ => unreachable!(),
                };
                let dst = self.temp();
                self.emit(MirInstr::Compare {
                    dst,
                    ty: operand_ty,
                    pred,
                    lhs,
                    rhs,
                });
                Ok(dst)
            }
            _ => {
                let bin = match op {
                    BinaryOp::Add => BinOp::Add,
                    BinaryOp::Sub => BinOp::Sub,
                    BinaryOp::Mul => BinOp::Mul,
                    BinaryOp::Div => BinOp::Div,
                    BinaryOp::Rem => BinOp::Rem,
                    BinaryOp::BitAnd => BinOp::And,
                    BinaryOp::BitOr => BinOp::Or,
                    BinaryOp::BitXor => BinOp::Xor,
                    BinaryOp::Shl => BinOp::Shl,
                    BinaryOp::Shr => BinOp::Shr,
                    _ => unreachable!(),
                };
                let dst = self.temp();
                self.emit(MirInstr::Binary {
                    dst,
                    ty: operand_ty.clone(),
                    op: bin,
                    lhs,
                    rhs,
                    checked: operand_ty.is_integer() && bin.is_checked(),
                });
                Ok(dst)
            }
        }
    }

    fn lower_cast(
        &mut self,
        expr: &Expr,
        inner: &Expr,
        ty: &TypeExpr,
        unchecked: bool,
    ) -> Result<VReg, Diagnostic> {
        let to = self
            .resolve_type_expr(ty)
            .map_err(|message| Diagnostic::error("E4008", message, ty.span))?;
        let from = self
            .expr_ty(inner, None)
            .ok_or_else(|| Diagnostic::error("E4008", "unknown cast source type", expr.span))?;
        let value = self.lower_expr(inner, Some(&from))?;
        let kind = cast_kind(&from, &to).ok_or_else(|| {
            Diagnostic::error(
                "E4008",
                format!("unsupported MIR cast from {from} to {to}"),
                expr.span,
            )
        })?;
        if !unchecked && from.is_integer() && to.is_integer() && int_width(&to) < int_width(&from) {
            // Narrowing casts are still emitted; the runtime range check is a
            // later-stage concern. We record the truncation explicitly.
        }
        let dst = self.temp();
        self.emit(MirInstr::Cast {
            dst,
            from,
            to,
            kind,
            value,
        });
        Ok(dst)
    }

    fn lower_array(&mut self, expr: &Expr, elements: &[Expr]) -> Result<VReg, Diagnostic> {
        let ty = self
            .expr_ty(expr, None)
            .ok_or_else(|| Diagnostic::error("E4008", "unknown array type", expr.span))?;
        let elem_ty = array_element_ty(&ty)
            .ok_or_else(|| Diagnostic::error("E4008", "invalid array type", expr.span))?;
        let mut lowered = Vec::with_capacity(elements.len());
        for element in elements {
            let value = self.lower_expr(element, Some(&elem_ty))?;
            // The array buffer owns one reference per direct map element
            // (v0.5 M23C 37th/38th slices); aggregate elements retain their
            // directly carried maps and mutable struct sources escape
            // (v0.5 M23C 60th slice: slot-precise for field projections).
            self.mark_object_arg_escape(element);
            self.mark_array_escape(element);
            let owned = self.element_owned(element, &elem_ty);
            let value = self.store_carried_value(value, &elem_ty, owned);
            lowered.push(value);
        }
        let dst = self.temp();
        self.emit(MirInstr::ArrayNew {
            dst,
            ty,
            elems: lowered,
        });
        Ok(dst)
    }

    fn lower_array_repeat(
        &mut self,
        expr: &Expr,
        elem: &Expr,
        len: &Expr,
    ) -> Result<VReg, Diagnostic> {
        let ty = self
            .expr_ty(expr, None)
            .ok_or_else(|| Diagnostic::error("E4008", "unknown array type", expr.span))?;
        let elem_ty = array_element_ty(&ty)
            .ok_or_else(|| Diagnostic::error("E4008", "invalid array type", expr.span))?;
        let value = self.lower_expr(elem, Some(&elem_ty))?;
        let ExprKind::Int(raw) = &len.kind else {
            return Err(Diagnostic::error(
                "E4008",
                "MIR lowering only supports literal repeat counts (M18 initial cut)",
                len.span,
            ));
        };
        let Some((count, _)) = parse_int_literal(raw) else {
            return Err(Diagnostic::error("E1004", "invalid repeat count", len.span));
        };
        if count < 0 || count > 4096 {
            return Err(Diagnostic::error(
                "E4008",
                "repeat count out of range for MIR lowering",
                len.span,
            ));
        }
        self.mark_object_arg_escape(elem);
        self.mark_array_escape(elem);
        let owned = self.value_expr_owned(elem, &elem_ty);
        if self.is_nested_array(&ty) {
            // Every slot owns a private 16-byte inner shell freed with the
            // buffer (v0.5 M23C 47th slice): transfer one fresh literal and
            // clone the remaining slots (a borrowed source is cloned for all).
            let transfer = self.fresh_array_shell_expr(elem);
            let mut slots = Vec::with_capacity(count as usize);
            for index in 0..count {
                if index == 0 && transfer {
                    slots.push(value);
                } else {
                    slots.push(self.clone_array_value(value, &elem_ty));
                }
            }
            let dst = self.temp();
            self.emit(MirInstr::ArrayNew {
                dst,
                ty,
                elems: slots,
            });
            return Ok(dst);
        }
        let value = if self.is_map_value(&elem_ty) {
            // Each repeated slot owns one direct map reference; the shared
            // buffer releases every slot at zero (v0.5 M23C 38th slice). An
            // owned source already contributes one reference.
            let extra = if owned { count.saturating_sub(1) } else { count };
            for _ in 0..extra {
                self.emit_map_retain(value);
            }
            value
        } else if self.value_carries_map(&elem_ty) {
            // Every aggregate slot owns its carried maps; the element walk
            // releases each slot again (M23C 40th slice).
            let extra = if owned { count.saturating_sub(1) } else { count };
            for _ in 0..extra {
                self.borrow_carried_value(value, &elem_ty);
            }
            value
        } else if owned {
            value
        } else {
            self.borrow_carried_value(value, &elem_ty)
        };
        let dst = self.temp();
        self.emit(MirInstr::ArrayNew {
            dst,
            ty,
            elems: vec![value; count as usize],
        });
        Ok(dst)
    }

    fn lower_struct_literal(
        &mut self,
        expr: &Expr,
        path: &Path,
        fields: &[FieldInit],
        hint: Option<&MirTy>,
    ) -> Result<VReg, Diagnostic> {
        let Some(name) = path.segments.last().map(|ident| ident.name.as_str()) else {
            return Err(Diagnostic::error(
                "E4008",
                "empty struct type path",
                expr.span,
            ));
        };
        let ast_ty = self.table.get(expr);
        let ty = self
            .expr_ty(expr, None)
            .or_else(|| ast_ty.as_ref().and_then(|ty| self.mir_ty_from_ty(ty)))
            .or_else(|| hint.cloned())
            .ok_or_else(|| Diagnostic::error("E4008", "unknown struct literal type", expr.span))?;
        let Some(definition) = self.decls.struct_def(name) else {
            return Err(Diagnostic::error(
                "E4008",
                format!("unknown struct `{name}` in MIR lowering"),
                expr.span,
            ));
        };
        let canonical_struct = match &ty {
            MirTy::Ptr(inner) => match inner.as_ref() {
                MirTy::Struct(name) | MirTy::Enum(name) => Some(name.clone()),
                _ => None,
            },
            _ => None,
        };
        let subst = match canonical_struct {
            Some(name) => self.field_subst_name(&name),
            None => self.field_subst(ast_ty),
        };
        // Clone the declaration data so the immutable borrow of `self.decls`
        // ends before lowering the initialisers (which needs `&mut self`).
        let field_specs = definition
            .fields
            .iter()
            .map(|(field_name, field_ty, default)| {
                (field_name.clone(), field_ty.clone(), default.clone())
            })
            .collect::<Vec<_>>();
        let mut field_types = Vec::with_capacity(field_specs.len());
        for (field_name, field_ty, default) in field_specs {
            let ty = self
                .resolve_type_expr_subst(&field_ty, &subst)
                .map_err(|message| Diagnostic::error("E4008", message, expr.span))?;
            field_types.push((field_name, ty, default));
        }
        let mut lowered = Vec::with_capacity(field_types.len());
        for (field_name, field_ty, default) in &field_types {
            let init = fields.iter().find(|init| &init.name.name == field_name);
            let source = match init {
                Some(init) => &init.value,
                None => match default {
                    Some(default) => default,
                    None => {
                        return Err(Diagnostic::error(
                            "E2001",
                            format!("missing field `{field_name}` in struct literal"),
                            expr.span,
                        ))
                    }
                },
            };
            let value = self.lower_expr(source, Some(field_ty))?;
            self.mark_object_arg_escape(source);
            self.mark_agg_array_escape(source);
            self.mark_array_escape(source);
            let owned = self.value_expr_owned(source, field_ty);
            let value = self.store_carried_value(value, field_ty, owned);
            lowered.push(value);
        }
        let dst = self.temp();
        self.emit(MirInstr::StructNew {
            dst,
            ty,
            fields: lowered,
        });
        Ok(dst)
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int_ty(int: IntTy) -> MirTy {
    match int {
        IntTy::I8 => MirTy::I8,
        IntTy::I16 => MirTy::I16,
        IntTy::I32 => MirTy::I32,
        IntTy::I64 => MirTy::I64,
        IntTy::U8 => MirTy::U8,
        IntTy::U16 => MirTy::U16,
        IntTy::U32 => MirTy::U32,
        IntTy::U64 => MirTy::U64,
    }
}

fn canonical_type_name(name: &str, args: &[MirTy]) -> String {
    if args.is_empty() {
        name.to_string()
    } else {
        format!(
            "{name}<{}>",
            args.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",")
        )
    }
}

fn array_element_ty(ty: &MirTy) -> Option<MirTy> {
    match ty {
        MirTy::Ptr(inner) => match inner.as_ref() {
            MirTy::Array(elem) => Some(elem.as_ref().clone()),
            MirTy::ArrayN(elem, _) => Some(elem.as_ref().clone()),
            _ => None,
        },
        _ => None,
    }
}

/// Split a builtin `Map<K, V>` checker type into its key and value types
/// (v0.5 M23C twenty-ninth slice).
fn map_key_value(ty: &Ty) -> Option<(&Ty, &Ty)> {
    match ty {
        Ty::Struct(name, args) if name == "Map" && args.len() == 2 => {
            Some((&args[0], &args[1]))
        }
        _ => None,
    }
}

/// Split a lowered `ptr<struct<Map<k,v>>>` MIR type into its key and value
/// types (v0.5 M23C thirtieth slice). Mirrors the bootstrap `map_kv_ty`.
fn map_kv_mir(ty: &MirTy) -> Option<(MirTy, MirTy)> {
    let MirTy::Ptr(inner) = ty else {
        return None;
    };
    let MirTy::Struct(name) = inner.as_ref() else {
        return None;
    };
    let body = name.strip_prefix("Map<")?.strip_suffix('>')?;
    let parts = split_mir_args(body)?;
    if parts.len() != 2 {
        return None;
    }
    Some((parse_mir_ty_text(parts[0])?, parse_mir_ty_text(parts[1])?))
}

/// First-slice map key subset: `Int` and `String`.
fn map_supported_key(ty: &MirTy) -> bool {
    matches!(ty, MirTy::I64 | MirTy::String)
}

/// First-slice map value subset: `Int`, `UInt8`, `Bool`, `Float64`, `Char`
/// and `String`.
fn map_supported_value(ty: &MirTy) -> bool {
    matches!(
        ty,
        MirTy::I64 | MirTy::U8 | MirTy::Bool | MirTy::F64 | MirTy::Char | MirTy::String
    )
}

fn int_width(ty: &MirTy) -> u32 {
    match ty {
        MirTy::I8 | MirTy::U8 => 8,
        MirTy::I16 | MirTy::U16 => 16,
        MirTy::I32 | MirTy::U32 | MirTy::Char => 32,
        _ => 64,
    }
}

/// Fold a module-rewritten builtin alias back to its canonical std module
/// name. Root modules keep `cli`; non-root modules rewrite the import alias
/// to `cli__m<unit>` so the merged program can carry several imports.
fn builtin_std_module(name: &str) -> Option<&'static str> {
    for module in crate::module::BUILTIN_STD_MODULES {
        if name == *module {
            return Some(module);
        }
        let Some(rest) = name.strip_prefix(module) else {
            continue;
        };
        let Some(ids) = rest.strip_prefix("__m") else {
            continue;
        };
        if ids
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_digit())
            && ids.chars().all(|ch| ch.is_ascii_digit() || ch == '_')
        {
            return Some(module);
        }
    }
    None
}

fn cast_kind(from: &MirTy, to: &MirTy) -> Option<CastKind> {
    if from == to {
        return Some(CastKind::Bitcast);
    }
    if from.is_integer() && to.is_integer() {
        return Some(if int_width(to) < int_width(from) {
            CastKind::Trunc
        } else if from.is_signed() {
            CastKind::SExt
        } else {
            CastKind::ZExt
        });
    }
    // `Char` is a 4-byte unsigned scalar; `as` accepts Char ↔ integer on both
    // sides (v0.5 M23C twenty-fifth slice).
    if matches!(from, MirTy::Char) && to.is_integer() {
        return Some(if int_width(to) < int_width(from) {
            CastKind::Trunc
        } else {
            CastKind::ZExt
        });
    }
    if from.is_integer() && matches!(to, MirTy::Char) {
        return Some(if int_width(to) < int_width(from) {
            CastKind::Trunc
        } else {
            CastKind::ZExt
        });
    }
    if from.is_integer() && to.is_float() {
        return Some(CastKind::IntToFloat);
    }
    if from.is_float() && to.is_integer() {
        return Some(CastKind::FloatToInt);
    }
    if from.is_float() && to.is_float() {
        return Some(CastKind::Bitcast);
    }
    None
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
        .collect()
}

fn render_mir_ty_name(ty: &MirTy) -> String {
    match ty {
        MirTy::String => "String".to_string(),
        MirTy::Ptr(inner) => match pointer_target_struct_enum_name(inner) {
            Some(name) => name.to_string(),
            None => inner.to_string(),
        },
        other => other.to_string(),
    }
}

/// Strip any number of pointer layers and return the struct/enum type name at
/// the end (a borrow of a struct value is `ptr<ptr<struct<T>>>` in lowering,
/// v0.5 M23C 110th slice). Non-struct/enum pointees keep `None` so the old
/// rendering is preserved.
fn pointer_target_struct_enum_name(ty: &MirTy) -> Option<&str> {
    match ty {
        MirTy::Ptr(inner) => pointer_target_struct_enum_name(inner),
        MirTy::Struct(name) | MirTy::Enum(name) => Some(name),
        _ => None,
    }
}

fn call_symbol(path: &Path, decls: &DeclInfo) -> String {
    let segments = path
        .segments
        .iter()
        .map(|segment| segment.name.as_str())
        .collect::<Vec<_>>();
    match segments.as_slice() {
        [name] => {
            if decls.functions.contains_key(*name) {
                format!("tess_fn_{name}")
            } else {
                // Built-in runtime primitive (print/format/panic/…).
                (*name).to_string()
            }
        }
        _ => segments.join("::"),
    }
}

fn parse_int_literal(raw: &str) -> Option<(i128, Option<IntTy>)> {
    let raw = raw.replace('_', "");
    let mut digits = raw.as_str();
    let mut suffix = None;
    // Match only the known integer suffixes so that hex digits such as `f` in
    // `0x1f` are not mistaken for a suffix.
    for candidate in ["i8", "i16", "i32", "i64", "u8", "u16", "u32", "u64"] {
        if let Some(prefix) = digits.strip_suffix(candidate) {
            digits = prefix;
            suffix = IntTy::from_suffix(candidate);
            break;
        }
    }
    let (radix, body) = if let Some(rest) = digits.strip_prefix("0x") {
        (16, rest)
    } else if let Some(rest) = digits.strip_prefix("0b") {
        (2, rest)
    } else if let Some(rest) = digits.strip_prefix("0o") {
        (8, rest)
    } else {
        (10, digits)
    };
    let value = i128::from_str_radix(body, radix).ok()?;
    Some((value, suffix))
}

fn parse_float_literal(raw: &str) -> Option<(f64, Option<FloatTy>)> {
    let raw = raw.replace('_', "");
    let (digits, suffix) = if let Some(value) = raw.strip_suffix("f32") {
        (value, Some(FloatTy::F32))
    } else if let Some(value) = raw.strip_suffix("f64") {
        (value, Some(FloatTy::F64))
    } else {
        (raw.as_str(), None)
    };
    digits.parse::<f64>().ok().map(|value| (value, suffix))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check_source_typed;

    fn lower_source(source: &str) -> MirProgram {
        let (outcome, table) = check_source_typed(source);
        assert!(
            outcome.diagnostics.is_empty(),
            "diagnostics: {:?}",
            outcome.diagnostics
        );
        lower_program(&outcome.program, &table, "x86_64-unknown-linux-gnu")
            .expect("lowering succeeds")
    }

    #[test]
    fn lowers_arithmetic_function() {
        let program = lower_source("fn add(a: Int, b: Int) -> Int {\n    return a + b;\n}\n");
        assert_eq!(program.functions.len(), 1);
        let function = &program.functions[0];
        assert_eq!(function.symbol, "tess_fn_add");
        assert_eq!(function.ret, MirTy::I64);
        assert_eq!(function.params.len(), 2);
        assert!(
            program.verify().is_empty(),
            "verify: {:?}",
            program.verify()
        );
        let text = program.render();
        assert!(text.contains(".func tess_fn_add (i64 v0, i64 v1) -> i64 {"));
        assert!(text.contains("add.checked"));
    }

    #[test]
    fn lower_test_program_emits_indexed_test_functions() {
        let source = concat!(
            "test \"first\" {\n",
            "    assert(true, \"ok\");\n",
            "}\n\n",
            "test \"second\" {\n",
            "    assert(true, \"ok\");\n",
            "}\n",
        );
        let (outcome, table) = check_source_typed(source);
        assert!(
            outcome.diagnostics.is_empty(),
            "diagnostics: {:?}",
            outcome.diagnostics
        );

        // Ordinary builds skip test blocks entirely.
        let ordinary = lower_program(&outcome.program, &table, "x86_64-unknown-linux-gnu")
            .expect("ordinary lowering succeeds");
        assert!(
            ordinary
                .functions
                .iter()
                .all(|function| !function.symbol.starts_with("tess_test_")),
            "{:?}",
            ordinary
                .functions
                .iter()
                .map(|function| &function.symbol)
                .collect::<Vec<_>>()
        );

        let tests = lower_test_program(&outcome.program, &table, "x86_64-unknown-linux-gnu")
            .expect("test lowering succeeds");
        assert!(tests.verify().is_empty(), "verify: {:?}", tests.verify());
        let mut functions: Vec<_> = tests.functions.iter().collect();
        functions.sort_by(|left, right| left.symbol.cmp(&right.symbol));
        let symbols: Vec<&str> = functions
            .iter()
            .map(|function| function.symbol.as_str())
            .collect();
        assert_eq!(symbols, ["tess_test_0", "tess_test_1"]);
        for function in functions {
            assert_eq!(function.ret, MirTy::Unit);
            assert!(function.params.is_empty());
            assert!(!function.export);
        }
    }

    #[test]
    fn unused_generic_function_emits_nothing() {
        let (outcome, table) =
            check_source_typed("fn id<T>(value: T) -> T {\n    return value;\n}\n");
        assert!(outcome.diagnostics.is_empty());
        let program = lower_program(&outcome.program, &table, "x86_64-unknown-linux-gnu")
            .expect("unused generic functions are accepted (M23C 27th slice)");
        assert!(
            program.functions.iter().all(|f| !f.symbol.contains("id")),
            "an uncalled generic must not be instantiated"
        );
    }
}

/// A piece of a `format` template (see `parse_format_template`).
enum FormatPart {
    Text(String),
    Hole,
}

/// Split a `format` template into literal text and `{}` placeholders.
/// `{{` and `}}` are escapes for literal braces, matching the previous LLVM
/// code generator.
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
