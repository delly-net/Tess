//! Abstract syntax tree for Tess (M0).
//!
//! The shapes intentionally follow §4 of the specification so that later
//! milestones (name resolution, type checking) can build on them directly.

use crate::span::Span;

#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    pub decls: Vec<Decl>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Ident {
    pub name: String,
    pub span: Span,
}

impl Ident {
    pub fn new(name: impl Into<String>, span: Span) -> Self {
        Self {
            name: name.into(),
            span,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    Public,
    Private,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Path {
    pub segments: Vec<Ident>,
    pub span: Span,
}

impl Path {
    pub fn last(&self) -> Option<&Ident> {
        self.segments.last()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Generics {
    pub params: Vec<GenericParam>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GenericParam {
    pub name: Ident,
    pub bounds: Vec<Path>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WhereClause {
    pub predicates: Vec<WherePredicate>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WherePredicate {
    pub name: Ident,
    pub bounds: Vec<Path>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Decl {
    Import(ImportDecl),
    Const(ConstDecl),
    TypeAlias(TypeAliasDecl),
    Struct(StructDecl),
    Enum(EnumDecl),
    Trait(TraitDecl),
    Impl(ImplDecl),
    Fn(FnDecl),
    Test(TestDecl),
}

/// One `extern fn` import declaration (v0.6.2): the bare C symbol name and the
/// optional declared library (`None` keeps the platform system library).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternImport {
    pub symbol: String,
    pub library: Option<String>,
}

impl Program {
    /// Bare C symbol names and optional declared libraries of `extern fn`
    /// declarations (v0.6.1/v0.6.2), sorted and de-duplicated. The linker
    /// allows these undefined references through the import tables of the
    /// declared library (or the platform system library when omitted).
    pub fn extern_imports(&self) -> Vec<ExternImport> {
        let mut imports: Vec<ExternImport> = self
            .decls
            .iter()
            .filter_map(|decl| match decl {
                Decl::Fn(function) if function.is_extern => Some(ExternImport {
                    symbol: function
                        .name
                        .name
                        .rsplit("::")
                        .next()
                        .unwrap_or(function.name.name.as_str())
                        .to_string(),
                    library: function.extern_library.clone(),
                }),
                _ => None,
            })
            .collect();
        imports.sort_by(|left, right| {
            left.symbol
                .cmp(&right.symbol)
                .then_with(|| left.library.cmp(&right.library))
        });
        imports.dedup();
        imports
    }
}

impl Decl {
    pub fn span(&self) -> Span {
        match self {
            Decl::Import(d) => d.span,
            Decl::Const(d) => d.span,
            Decl::TypeAlias(d) => d.span,
            Decl::Struct(d) => d.span,
            Decl::Enum(d) => d.span,
            Decl::Trait(d) => d.span,
            Decl::Impl(d) => d.span,
            Decl::Fn(d) => d.span,
            Decl::Test(d) => d.span,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImportDecl {
    pub visibility: Visibility,
    pub source: ImportSource,
    /// Internal explicit alias used when the module loader lowers a built-in
    /// standard library import into a per-module unique alias. Source-level
    /// imports always leave this as `None` (the alias is the last path
    /// segment), and `import <module> as <alias>;` is rejected by `E2001`.
    pub alias: Option<Ident>,
    pub span: Span,
}

impl ImportDecl {
    pub fn module_path(&self) -> Option<&Path> {
        match &self.source {
            ImportSource::Module(path) => Some(path),
            ImportSource::File(_) => None,
        }
    }

    /// The name this import binds in the importing module's namespace.
    pub fn alias_name(&self) -> Option<&Ident> {
        if let Some(alias) = &self.alias {
            return Some(alias);
        }
        match &self.source {
            ImportSource::Module(path) => path.segments.last(),
            ImportSource::File(file) => Some(&file.alias),
        }
    }

    /// Full `a::b` module path for built-in standard library dispatch.
    pub fn module_full(&self) -> Option<String> {
        self.module_path().map(|path| {
            path.segments
                .iter()
                .map(|segment| segment.name.as_str())
                .collect::<Vec<_>>()
                .join("::")
        })
    }
}

/// Where an `import` declaration takes its definitions from.
#[derive(Debug, Clone, PartialEq)]
pub enum ImportSource {
    /// Existing `import std::fs;` / `import plugin::name;` form.
    Module(Path),
    /// v0.4 `import "relative/path.tess" as alias;` form.
    File(FileImport),
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileImport {
    /// Raw decoded string literal contents (as written, before validation).
    pub path: String,
    pub path_span: Span,
    pub alias: Ident,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConstDecl {
    pub visibility: Visibility,
    pub name: Ident,
    pub ty: TypeExpr,
    pub value: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypeAliasDecl {
    pub visibility: Visibility,
    pub name: Ident,
    pub ty: TypeExpr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StructDecl {
    pub visibility: Visibility,
    pub name: Ident,
    pub generics: Option<Generics>,
    pub fields: Vec<FieldDecl>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldDecl {
    pub visibility: Visibility,
    pub mutable: bool,
    pub name: Ident,
    pub ty: TypeExpr,
    pub default: Option<Expr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumDecl {
    pub visibility: Visibility,
    pub name: Ident,
    pub generics: Option<Generics>,
    pub variants: Vec<EnumVariant>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumVariant {
    pub name: Ident,
    pub payload: Vec<TypeExpr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraitDecl {
    pub visibility: Visibility,
    pub name: Ident,
    pub generics: Option<Generics>,
    pub methods: Vec<TraitMethod>,
    pub span: Span,
}

/// One trait method declaration (v0.5 M23C 35th slice): `fn sig;` or a
/// default implementation `fn sig { ... }`.
#[derive(Debug, Clone, PartialEq)]
pub struct TraitMethod {
    pub sig: FnSig,
    pub default: Option<Block>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FnSig {
    pub name: Ident,
    pub params: Vec<Param>,
    pub ret: TypeExpr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImplDecl {
    pub visibility: Visibility,
    /// Impl-level type parameters (`impl<T> Box<T>`) v0.5 M23C 34th slice.
    pub generics: Option<Generics>,
    pub trait_ty: Option<TypeExpr>,
    pub self_ty: TypeExpr,
    pub methods: Vec<FnDecl>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FnDecl {
    pub visibility: Visibility,
    pub name: Ident,
    pub generics: Option<Generics>,
    pub params: Vec<Param>,
    pub ret: TypeExpr,
    pub where_clause: Option<WhereClause>,
    pub body: Block,
    /// `extern fn` declaration of a system-library function (v0.6.1): the body
    /// is empty and calls lower to the bare C symbol name.
    pub is_extern: bool,
    /// Declared library name of `extern "lib" fn ...` (v0.6.2); `None` uses the
    /// platform system library (`libc.so.6` on Linux, `kernel32.dll` on
    /// Windows).
    pub extern_library: Option<String>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TestDecl {
    pub visibility: Visibility,
    pub description: String,
    pub body: Block,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub name: Ident,
    /// `None` is only produced for a bare `self` receiver.
    pub ty: Option<TypeExpr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    Let(LetStmt),
    Expr(ExprStmt),
    Assign(AssignStmt),
    If(IfStmt),
    While(WhileStmt),
    For(ForStmt),
    Match(MatchStmt),
    Return(ReturnStmt),
    Break(Span),
    Continue(Span),
    Block(Block),
}

#[derive(Debug, Clone, PartialEq)]
pub struct LetStmt {
    pub mutable: bool,
    pub name: Ident,
    pub ty: Option<TypeExpr>,
    pub value: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExprStmt {
    pub expr: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AssignStmt {
    pub target: Expr,
    pub op: AssignOp,
    pub value: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    Assign,
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
    RemAssign,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IfStmt {
    pub cond: Expr,
    pub then_block: Block,
    pub else_branch: Option<ElseBranch>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ElseBranch {
    ElseIf(Box<IfStmt>),
    Else(Block),
}

#[derive(Debug, Clone, PartialEq)]
pub struct WhileStmt {
    pub cond: Expr,
    pub body: Block,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ForStmt {
    pub var: Ident,
    /// Iterable expression. When `range_end` is present this is the range start.
    pub iter: Expr,
    pub range_end: Option<Expr>,
    pub body: Block,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MatchStmt {
    pub scrutinee: Expr,
    pub arms: Vec<MatchArm>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MatchArm {
    /// `None` represents a `default` arm.
    pub pattern: Option<Pattern>,
    pub body: Block,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReturnStmt {
    pub value: Option<Expr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    /// Raw integer literal text (including base prefix and suffix).
    Int(String),
    /// Raw float literal text.
    Float(String),
    Str(String),
    Char(char),
    Bool(bool),
    Unit,
    None,
    SelfExpr,
    Path(Path),
    Call {
        callee: Box<Expr>,
        args: Vec<Expr>,
    },
    MethodCall {
        receiver: Box<Expr>,
        method: Ident,
        args: Vec<Expr>,
    },
    Field {
        receiver: Box<Expr>,
        field: Ident,
    },
    Index {
        target: Box<Expr>,
        index: Box<Expr>,
    },
    Unary {
        op: UnaryOp,
        operand: Box<Expr>,
    },
    Binary {
        left: Box<Expr>,
        op: BinaryOp,
        right: Box<Expr>,
    },
    Cast {
        expr: Box<Expr>,
        ty: TypeExpr,
        unchecked: bool,
    },
    Try(Box<Expr>),
    Array(Vec<Expr>),
    ArrayRepeat {
        elem: Box<Expr>,
        len: Box<Expr>,
    },
    StructLiteral {
        ty: Path,
        fields: Vec<FieldInit>,
    },
    Lambda {
        params: Vec<Param>,
        ret: TypeExpr,
        body: Block,
    },
    Paren(Box<Expr>),
    UnsafeBlock(Block),
    /// Placeholder produced after a parse error.
    Error,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldInit {
    pub name: Ident,
    pub value: Expr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Pos,
    Not,
    BitNot,
    Ref { mutable: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PatternKind {
    Literal(Expr),
    Wildcard,
    None,
    /// `Ident`, `some(p)`, `ok(p)`, `err(p)` or `Variant(p, ...)`.
    Variant {
        name: Ident,
        args: Option<Vec<Pattern>>,
    },
    /// Placeholder produced after a parse error.
    Error,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypeExpr {
    pub kind: TypeExprKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TypeExprKind {
    Path {
        path: Path,
        args: Vec<TypeExpr>,
    },
    Array {
        elem: Box<TypeExpr>,
        len: Option<Box<Expr>>,
    },
    Ref {
        mutable: bool,
        ty: Box<TypeExpr>,
    },
    Fn {
        params: Vec<TypeExpr>,
        ret: Box<TypeExpr>,
    },
    Unit,
    /// `T?` — sugar for `Option<T>`.
    Option(Box<TypeExpr>),
    /// Placeholder produced after a parse error.
    Error,
}
