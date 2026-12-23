//! Recursive-descent parser for Tess (§4 of the specification).
//!
//! The parser is designed for LL(1)-style disambiguation and recovers from
//! errors so that a single run reports as many diagnostics as possible.

use crate::ast::*;
use crate::diagnostic::Diagnostic;
use crate::span::Span;
use crate::token::{Token, TokenKind};

pub struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    diagnostics: Vec<Diagnostic>,
    allow_struct_literals: bool,
}

impl Parser {
    pub fn new(tokens: Vec<Token>, diagnostics: Vec<Diagnostic>) -> Self {
        debug_assert!(!tokens.is_empty(), "lexer must emit an Eof token");
        Self {
            tokens,
            pos: 0,
            diagnostics,
            allow_struct_literals: true,
        }
    }

    pub fn into_diagnostics(self) -> Vec<Diagnostic> {
        self.diagnostics
    }

    // ---------------------------------------------------------------------
    // Token helpers
    // ---------------------------------------------------------------------

    fn peek_kind(&self) -> TokenKind {
        self.tokens[self.pos].kind
    }

    fn check(&self, kind: TokenKind) -> bool {
        self.peek_kind() == kind
    }

    fn at_eof(&self) -> bool {
        self.check(TokenKind::Eof)
    }

    fn current_span(&self) -> Span {
        self.tokens[self.pos].span
    }

    fn prev_span(&self) -> Span {
        if self.pos == 0 {
            self.tokens[0].span
        } else {
            self.tokens[self.pos - 1].span
        }
    }

    fn bump(&mut self) -> Token {
        let token = self.tokens[self.pos].clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        token
    }

    fn eat(&mut self, kind: TokenKind) -> Option<Token> {
        if self.check(kind) {
            Some(self.bump())
        } else {
            None
        }
    }

    fn error(&mut self, code: &'static str, message: impl Into<String>) {
        let span = self.current_span();
        self.diagnostics
            .push(Diagnostic::error(code, message, span));
    }

    fn found(&self) -> String {
        let token = &self.tokens[self.pos];
        if token.kind == TokenKind::Eof {
            "end of file".to_string()
        } else {
            format!("`{}`", token.text)
        }
    }

    fn expect(&mut self, kind: TokenKind, code: &'static str, message: &str) -> Option<Token> {
        if self.check(kind) {
            Some(self.bump())
        } else {
            let found = self.found();
            self.error(code, format!("{message}, found {found}"));
            None
        }
    }

    fn expect_semi(&mut self) {
        self.expect(TokenKind::Semi, "E2001", "expected `;` after statement");
    }

    fn expect_ident(&mut self, message: &str) -> Option<Ident> {
        if self.check(TokenKind::Ident) {
            let token = self.bump();
            Some(Ident::new(token.text, token.span))
        } else {
            let found = self.found();
            self.error("E2007", format!("{message}, found {found}"));
            None
        }
    }

    // ---------------------------------------------------------------------
    // Program and declarations
    // ---------------------------------------------------------------------

    pub fn parse_program(&mut self) -> Program {
        let start = self.current_span();
        let mut decls = Vec::new();

        while !self.at_eof() {
            let before = self.pos;
            if self.check(TokenKind::KwImport) {
                if let Some(import) = self.parse_import(Visibility::Private) {
                    decls.push(Decl::Import(import));
                }
            } else if let Some(decl) = self.parse_top_decl() {
                decls.push(decl);
            }
            if self.pos == before {
                self.bump();
            }
        }

        let end = self.current_span();
        Program {
            decls,
            span: start.merge(end),
        }
    }

    fn parse_top_decl(&mut self) -> Option<Decl> {
        let visibility = if self.eat(TokenKind::KwPub).is_some() {
            Visibility::Public
        } else {
            Visibility::Private
        };

        if self.check(TokenKind::Ident) && self.tokens[self.pos].text == "extern" {
            return self.parse_extern_decl(visibility).map(Decl::Fn);
        }

        match self.peek_kind() {
            TokenKind::KwImport => self.parse_import(visibility).map(Decl::Import),
            TokenKind::KwConst => self.parse_const(visibility).map(Decl::Const),
            TokenKind::KwType => self.parse_type_alias(visibility).map(Decl::TypeAlias),
            TokenKind::KwStruct => self.parse_struct(visibility).map(Decl::Struct),
            TokenKind::KwEnum => self.parse_enum(visibility).map(Decl::Enum),
            TokenKind::KwTrait => self.parse_trait(visibility).map(Decl::Trait),
            TokenKind::KwImpl => self.parse_impl(visibility).map(Decl::Impl),
            TokenKind::KwFn => self.parse_fn_decl(visibility).map(Decl::Fn),
            TokenKind::KwTest => self.parse_test(visibility).map(Decl::Test),
            _ => {
                let found = self.found();
                self.error(
                    "E2007",
                    format!("expected a top-level declaration, found {found}"),
                );
                None
            }
        }
    }

    fn parse_import(&mut self, visibility: Visibility) -> Option<ImportDecl> {
        let start = self.bump().span; // import
        if self.check(TokenKind::StrLit) {
            let path_token = self.bump();
            let path = path_token.text;
            let path_span = path_token.span;
            if self.eat(TokenKind::KwAs).is_none() {
                let found = self.found();
                self.error(
                    "E2002",
                    format!("expected `as` after file import path, found {found}"),
                );
            }
            let alias = self.expect_ident("expected identifier after `as`")?;
            self.expect_semi();
            let span = start.merge(self.prev_span());
            return Some(ImportDecl {
                visibility,
                source: ImportSource::File(FileImport {
                    path,
                    path_span,
                    alias,
                }),
                alias: None,
                span,
            });
        }
        let module = self.parse_path()?;
        self.expect_semi();
        let span = start.merge(self.prev_span());
        Some(ImportDecl {
            visibility,
            source: ImportSource::Module(module),
            alias: None,
            span,
        })
    }

    fn parse_const(&mut self, visibility: Visibility) -> Option<ConstDecl> {
        let start = self.bump().span; // const
        let name = self.expect_ident("expected constant name")?;
        self.expect(
            TokenKind::Colon,
            "E2002",
            "expected `:` after constant name",
        );
        let ty = self.parse_type();
        self.expect(TokenKind::Eq, "E2002", "expected `=` before constant value");
        let value = self.parse_expr();
        self.expect_semi();
        Some(ConstDecl {
            visibility,
            name,
            ty,
            value,
            span: start.merge(self.prev_span()),
        })
    }

    fn parse_type_alias(&mut self, visibility: Visibility) -> Option<TypeAliasDecl> {
        let start = self.bump().span; // type
        let name = self.expect_ident("expected type alias name")?;
        self.expect(TokenKind::Eq, "E2002", "expected `=` in type alias");
        let ty = self.parse_type();
        self.expect_semi();
        Some(TypeAliasDecl {
            visibility,
            name,
            ty,
            span: start.merge(self.prev_span()),
        })
    }

    fn parse_struct(&mut self, visibility: Visibility) -> Option<StructDecl> {
        let start = self.bump().span; // struct
        let name = self.expect_ident("expected struct name")?;
        let generics = if self.check(TokenKind::Lt) {
            Some(self.parse_generics())
        } else {
            None
        };
        self.expect(TokenKind::LBrace, "E2002", "expected `{` after struct name");

        let mut fields = Vec::new();
        while !self.check(TokenKind::RBrace) && !self.at_eof() {
            let before = self.pos;
            let field_start = self.current_span();
            let field_visibility = if self.eat(TokenKind::KwPub).is_some() {
                Visibility::Public
            } else {
                Visibility::Private
            };
            let mutable = self.eat(TokenKind::KwVar).is_some();
            let Some(field_name) = self.expect_ident("expected field name") else {
                if self.pos == before {
                    self.bump();
                }
                continue;
            };
            self.expect(TokenKind::Colon, "E2002", "expected `:` after field name");
            let ty = self.parse_type();
            let default = if self.eat(TokenKind::Eq).is_some() {
                Some(self.parse_expr())
            } else {
                None
            };
            if self.eat(TokenKind::Comma).is_none() && !self.check(TokenKind::RBrace) {
                self.error("E2001", "expected `,` between struct fields");
            }
            fields.push(FieldDecl {
                visibility: field_visibility,
                mutable,
                name: field_name,
                ty,
                default,
                span: field_start.merge(self.prev_span()),
            });
        }
        self.expect(TokenKind::RBrace, "E2003", "expected `}` to close struct");

        Some(StructDecl {
            visibility,
            name,
            generics,
            fields,
            span: start.merge(self.prev_span()),
        })
    }

    fn parse_enum(&mut self, visibility: Visibility) -> Option<EnumDecl> {
        let start = self.bump().span; // enum
        let name = self.expect_ident("expected enum name")?;
        let generics = if self.check(TokenKind::Lt) {
            Some(self.parse_generics())
        } else {
            None
        };
        self.expect(TokenKind::LBrace, "E2002", "expected `{` after enum name");

        let mut variants = Vec::new();
        while !self.check(TokenKind::RBrace) && !self.at_eof() {
            let before = self.pos;
            let variant_start = self.current_span();
            let Some(variant_name) = self.expect_ident("expected enum variant name") else {
                if self.pos == before {
                    self.bump();
                }
                continue;
            };
            let mut payload = Vec::new();
            if self.eat(TokenKind::LParen).is_some() {
                if !self.check(TokenKind::RParen) {
                    loop {
                        payload.push(self.parse_type());
                        if self.eat(TokenKind::Comma).is_none() {
                            break;
                        }
                        if self.check(TokenKind::RParen) {
                            break;
                        }
                    }
                }
                self.expect(
                    TokenKind::RParen,
                    "E2005",
                    "expected `)` after enum payload",
                );
            }
            if self.eat(TokenKind::Comma).is_none() && !self.check(TokenKind::RBrace) {
                self.error("E2001", "expected `,` between enum variants");
            }
            variants.push(EnumVariant {
                name: variant_name,
                payload,
                span: variant_start.merge(self.prev_span()),
            });
        }
        self.expect(TokenKind::RBrace, "E2003", "expected `}` to close enum");

        Some(EnumDecl {
            visibility,
            name,
            generics,
            variants,
            span: start.merge(self.prev_span()),
        })
    }

    fn parse_trait(&mut self, visibility: Visibility) -> Option<TraitDecl> {
        let start = self.bump().span; // trait
        let name = self.expect_ident("expected trait name")?;
        let generics = if self.check(TokenKind::Lt) {
            Some(self.parse_generics())
        } else {
            None
        };
        self.expect(TokenKind::LBrace, "E2002", "expected `{` after trait name");

        let mut methods = Vec::new();
        while !self.check(TokenKind::RBrace) && !self.at_eof() {
            let before = self.pos;
            if self.check(TokenKind::KwFn) {
                let fn_start = self.bump().span;
                let Some(method) = self.parse_trait_method(fn_start) else {
                    if self.pos == before {
                        self.bump();
                    }
                    continue;
                };
                methods.push(method);
            } else {
                let found = self.found();
                self.error(
                    "E2007",
                    format!("expected `fn` in trait body, found {found}"),
                );
                self.bump();
            }
        }
        self.expect(TokenKind::RBrace, "E2003", "expected `}` to close trait");

        Some(TraitDecl {
            visibility,
            name,
            generics,
            methods,
            span: start.merge(self.prev_span()),
        })
    }

    fn parse_trait_method(&mut self, start: Span) -> Option<TraitMethod> {
        let name = self.expect_ident("expected method name")?;
        let params = self.parse_param_list();
        let ret = self.parse_optional_return_type();
        // A method body turns the signature into a default implementation
        // (v0.5 M23C 35th slice); `;` keeps the abstract form.
        let default = if self.check(TokenKind::LBrace) {
            Some(self.parse_block())
        } else {
            self.expect_semi();
            None
        };
        let sig = FnSig {
            name,
            params,
            ret,
            span: start.merge(self.prev_span()),
        };
        Some(TraitMethod { sig, default })
    }

    fn parse_impl(&mut self, visibility: Visibility) -> Option<ImplDecl> {
        let start = self.bump().span; // impl
        // Impl-level type parameters (`impl<T> Box<T>`, v0.5 M23C 34th slice).
        let generics = if self.check(TokenKind::Lt) {
            Some(self.parse_generics())
        } else {
            None
        };
        let first = self.parse_type();
        let (trait_ty, self_ty) = if self.eat(TokenKind::KwFor).is_some() {
            (Some(first), self.parse_type())
        } else {
            (None, first)
        };
        self.expect(TokenKind::LBrace, "E2002", "expected `{` after impl header");

        let mut methods = Vec::new();
        while !self.check(TokenKind::RBrace) && !self.at_eof() {
            let before = self.pos;
            if self.check(TokenKind::KwFn) || self.check(TokenKind::KwPub) {
                let method_visibility = if self.eat(TokenKind::KwPub).is_some() {
                    Visibility::Public
                } else {
                    Visibility::Private
                };
                if self.check(TokenKind::KwFn) {
                    if let Some(method) = self.parse_fn_decl(method_visibility) {
                        methods.push(method);
                    }
                } else {
                    let found = self.found();
                    self.error(
                        "E2007",
                        format!("expected `fn` in impl body, found {found}"),
                    );
                    self.bump();
                }
            } else {
                let found = self.found();
                self.error(
                    "E2007",
                    format!("expected `fn` in impl body, found {found}"),
                );
                self.bump();
            }
            if self.pos == before {
                self.bump();
            }
        }
        self.expect(TokenKind::RBrace, "E2003", "expected `}` to close impl");

        Some(ImplDecl {
            visibility,
            generics,
            trait_ty,
            self_ty,
            methods,
            span: start.merge(self.prev_span()),
        })
    }

    fn parse_fn_decl(&mut self, visibility: Visibility) -> Option<FnDecl> {
        let start = self.bump().span; // fn
        let name = self.expect_ident("expected function name")?;
        let generics = if self.check(TokenKind::Lt) {
            Some(self.parse_generics())
        } else {
            None
        };
        let params = self.parse_param_list();
        let ret = self.parse_optional_return_type();
        let where_clause = if self.eat(TokenKind::KwWhere).is_some() {
            Some(self.parse_where_clause())
        } else {
            None
        };
        let body = self.parse_block();
        Some(FnDecl {
            visibility,
            name,
            generics,
            params,
            ret,
            where_clause,
            body,
            is_extern: false,
            extern_library: None,
            span: start.merge(self.prev_span()),
        })
    }

    /// Parse `extern ["lib"] fn name(params) -> Ret;` (v0.6.1/v0.6.2).
    /// `extern` is a contextual identifier, not a keyword, so the 33-keyword
    /// table stays unchanged. An optional string literal between `extern` and
    /// `fn` names the third-party `.dll`/`.so` library; omitting it keeps the
    /// platform system library. Extern declarations have no body; a `{` is
    /// rejected.
    fn parse_extern_decl(&mut self, visibility: Visibility) -> Option<FnDecl> {
        let start = self.bump().span; // extern
        let extern_library = self
            .eat(TokenKind::StrLit)
            .map(|token| token.text.clone());
        if self.eat(TokenKind::KwFn).is_none() {
            let found = self.found();
            self.error(
                "E2007",
                format!("expected `fn` after `extern`, found {found}"),
            );
            return None;
        }
        let name = self.expect_ident("expected function name")?;
        let generics = if self.check(TokenKind::Lt) {
            Some(self.parse_generics())
        } else {
            None
        };
        let params = self.parse_param_list();
        let ret = self.parse_optional_return_type();
        let where_clause = if self.eat(TokenKind::KwWhere).is_some() {
            Some(self.parse_where_clause())
        } else {
            None
        };
        if self.check(TokenKind::LBrace) {
            self.error(
                "E2007",
                "extern function declarations must end with `;` (no body)",
            );
            let _ = self.parse_block();
        } else {
            self.expect_semi();
        }
        let span = start.merge(self.prev_span());
        Some(FnDecl {
            visibility,
            name,
            generics,
            params,
            ret,
            where_clause,
            body: Block {
                stmts: Vec::new(),
                span,
            },
            is_extern: true,
            extern_library,
            span,
        })
    }

    fn parse_test(&mut self, visibility: Visibility) -> Option<TestDecl> {
        let start = self.bump().span; // test
        let description = if self.check(TokenKind::StrLit) {
            self.bump().text
        } else {
            let found = self.found();
            self.error(
                "E2007",
                format!("expected string literal after `test`, found {found}"),
            );
            String::new()
        };
        let body = self.parse_block();
        Some(TestDecl {
            visibility,
            description,
            body,
            span: start.merge(self.prev_span()),
        })
    }

    fn parse_optional_return_type(&mut self) -> TypeExpr {
        if self.eat(TokenKind::Arrow).is_some() {
            self.parse_type()
        } else {
            TypeExpr {
                kind: TypeExprKind::Unit,
                span: self.prev_span(),
            }
        }
    }

    fn parse_generics(&mut self) -> Generics {
        let start = self.bump().span; // <
        let mut params = Vec::new();
        loop {
            let param_start = self.current_span();
            let Some(name) = self.expect_ident("expected generic parameter name") else {
                break;
            };
            let mut bounds = Vec::new();
            if self.eat(TokenKind::Colon).is_some() {
                bounds = self.parse_bounds();
            }
            params.push(GenericParam {
                name,
                bounds,
                span: param_start.merge(self.prev_span()),
            });
            if self.eat(TokenKind::Comma).is_none() {
                break;
            }
            if self.check(TokenKind::Gt) || self.check(TokenKind::Shr) {
                break;
            }
        }
        self.expect_gt("expected `>` to close generic parameters");
        Generics {
            params,
            span: start.merge(self.prev_span()),
        }
    }

    fn parse_where_clause(&mut self) -> WhereClause {
        let start = self.prev_span(); // where
        let mut predicates = Vec::new();
        loop {
            let predicate_start = self.current_span();
            let Some(name) = self.expect_ident("expected type parameter in `where` clause") else {
                break;
            };
            self.expect(TokenKind::Colon, "E2002", "expected `:` in `where` clause");
            let bounds = self.parse_bounds();
            predicates.push(WherePredicate {
                name,
                bounds,
                span: predicate_start.merge(self.prev_span()),
            });
            if self.eat(TokenKind::Comma).is_none() {
                break;
            }
        }
        WhereClause {
            predicates,
            span: start.merge(self.prev_span()),
        }
    }

    fn parse_bounds(&mut self) -> Vec<Path> {
        let mut bounds = Vec::new();
        if let Some(path) = self.parse_path() {
            bounds.push(path);
            while self.eat(TokenKind::Plus).is_some() {
                match self.parse_path() {
                    Some(path) => bounds.push(path),
                    None => break,
                }
            }
        }
        bounds
    }

    fn parse_param_list(&mut self) -> Vec<Param> {
        self.expect(TokenKind::LParen, "E2004", "expected `(`");
        let mut params = Vec::new();
        if !self.check(TokenKind::RParen) {
            loop {
                let param_start = self.current_span();
                if self.check(TokenKind::KwSelf) {
                    let token = self.bump();
                    let name = Ident::new("self", token.span);
                    let ty = if self.eat(TokenKind::Colon).is_some() {
                        Some(self.parse_type())
                    } else {
                        None
                    };
                    params.push(Param {
                        name,
                        ty,
                        span: param_start.merge(self.prev_span()),
                    });
                } else {
                    let Some(name) = self.expect_ident("expected parameter name") else {
                        break;
                    };
                    self.expect(
                        TokenKind::Colon,
                        "E2002",
                        "expected `:` after parameter name",
                    );
                    let ty = self.parse_type();
                    params.push(Param {
                        name,
                        ty: Some(ty),
                        span: param_start.merge(self.prev_span()),
                    });
                }
                if self.eat(TokenKind::Comma).is_none() {
                    break;
                }
                if self.check(TokenKind::RParen) {
                    break;
                }
            }
        }
        self.expect(TokenKind::RParen, "E2005", "expected `)` after parameters");
        params
    }

    fn parse_block(&mut self) -> Block {
        let start = self.current_span();
        let has_brace = self.eat(TokenKind::LBrace).is_some();
        if !has_brace {
            self.error("E2002", "expected `{` to open block");
        }

        let mut stmts = Vec::new();
        while !self.check(TokenKind::RBrace) && !self.at_eof() {
            let before = self.pos;
            if let Some(stmt) = self.parse_statement() {
                stmts.push(stmt);
            }
            if self.pos == before {
                self.bump();
            }
        }

        if self.check(TokenKind::RBrace) {
            let end = self.bump().span;
            Block {
                stmts,
                span: start.merge(end),
            }
        } else {
            self.error("E2003", "expected `}` to close block");
            Block {
                stmts,
                span: start.merge(self.prev_span()),
            }
        }
    }

    // ---------------------------------------------------------------------
    // Statements
    // ---------------------------------------------------------------------

    fn parse_statement(&mut self) -> Option<Stmt> {
        match self.peek_kind() {
            TokenKind::KwLet => self.parse_let(false),
            TokenKind::KwVar => self.parse_let(true),
            TokenKind::KwIf => self.parse_if().map(Stmt::If),
            TokenKind::KwWhile => self.parse_while().map(Stmt::While),
            TokenKind::KwFor => self.parse_for().map(Stmt::For),
            TokenKind::KwMatch => self.parse_match().map(Stmt::Match),
            TokenKind::KwReturn => self.parse_return(),
            TokenKind::KwBreak => {
                let start = self.bump().span;
                self.expect_semi();
                Some(Stmt::Break(start.merge(self.prev_span())))
            }
            TokenKind::KwContinue => {
                let start = self.bump().span;
                self.expect_semi();
                Some(Stmt::Continue(start.merge(self.prev_span())))
            }
            TokenKind::LBrace => Some(Stmt::Block(self.parse_block())),
            _ => self.parse_expr_or_assign(),
        }
    }

    fn parse_let(&mut self, mutable: bool) -> Option<Stmt> {
        let start = self.bump().span;
        let name = self.expect_ident("expected variable name")?;
        let ty = if self.eat(TokenKind::Colon).is_some() {
            Some(self.parse_type())
        } else {
            None
        };
        self.expect(TokenKind::Eq, "E2002", "expected `=` in binding");
        let value = self.parse_expr();
        self.expect_semi();
        Some(Stmt::Let(LetStmt {
            mutable,
            name,
            ty,
            value,
            span: start.merge(self.prev_span()),
        }))
    }

    fn parse_if(&mut self) -> Option<IfStmt> {
        let start = self.bump().span; // if
        let cond = self.parse_condition("if");
        let then_block = self.parse_block();
        let else_branch = if self.eat(TokenKind::KwElse).is_some() {
            if self.check(TokenKind::KwIf) {
                self.parse_if()
                    .map(|nested| ElseBranch::ElseIf(Box::new(nested)))
            } else {
                Some(ElseBranch::Else(self.parse_block()))
            }
        } else {
            None
        };
        Some(IfStmt {
            cond,
            then_block,
            else_branch,
            span: start.merge(self.prev_span()),
        })
    }

    fn parse_while(&mut self) -> Option<WhileStmt> {
        let start = self.bump().span; // while
        let cond = self.parse_condition("while");
        let body = self.parse_block();
        Some(WhileStmt {
            cond,
            body,
            span: start.merge(self.prev_span()),
        })
    }

    fn parse_for(&mut self) -> Option<ForStmt> {
        let start = self.bump().span; // for
        self.expect(TokenKind::LParen, "E2004", "expected `(` after `for`");
        let var = self.expect_ident("expected loop variable")?;
        self.expect(TokenKind::KwIn, "E2007", "expected `in` in `for` loop");

        let old = self.allow_struct_literals;
        self.allow_struct_literals = false;
        let iter = self.parse_expr();
        self.allow_struct_literals = old;

        let range_end = if self.eat(TokenKind::DotDot).is_some() {
            let old = self.allow_struct_literals;
            self.allow_struct_literals = false;
            let end = self.parse_expr();
            self.allow_struct_literals = old;
            Some(end)
        } else {
            None
        };

        self.expect(
            TokenKind::RParen,
            "E2005",
            "expected `)` after `for` header",
        );
        let body = self.parse_block();
        Some(ForStmt {
            var,
            iter,
            range_end,
            body,
            span: start.merge(self.prev_span()),
        })
    }

    fn parse_match(&mut self) -> Option<MatchStmt> {
        let start = self.bump().span; // match
        let scrutinee = self.parse_condition("match");
        self.expect(
            TokenKind::LBrace,
            "E2002",
            "expected `{` after match expression",
        );

        let mut arms = Vec::new();
        while !self.check(TokenKind::RBrace) && !self.at_eof() {
            let arm_start = self.current_span();
            if self.eat(TokenKind::KwCase).is_some() {
                let pattern = self.parse_pattern();
                self.expect(
                    TokenKind::FatArrow,
                    "E2007",
                    "expected `=>` after match pattern",
                );
                let body = self.parse_block();
                arms.push(MatchArm {
                    pattern: Some(pattern),
                    body,
                    span: arm_start.merge(self.prev_span()),
                });
            } else if self.eat(TokenKind::KwDefault).is_some() {
                self.expect(
                    TokenKind::FatArrow,
                    "E2007",
                    "expected `=>` after `default`",
                );
                let body = self.parse_block();
                arms.push(MatchArm {
                    pattern: None,
                    body,
                    span: arm_start.merge(self.prev_span()),
                });
            } else {
                let found = self.found();
                self.error(
                    "E2007",
                    format!("expected `case` or `default` in match, found {found}"),
                );
                self.bump();
            }
        }
        self.expect(TokenKind::RBrace, "E2003", "expected `}` to close match");
        Some(MatchStmt {
            scrutinee,
            arms,
            span: start.merge(self.prev_span()),
        })
    }

    fn parse_return(&mut self) -> Option<Stmt> {
        let start = self.bump().span; // return
        let value = if self.check(TokenKind::Semi) {
            None
        } else {
            Some(self.parse_expr())
        };
        self.expect_semi();
        Some(Stmt::Return(ReturnStmt {
            value,
            span: start.merge(self.prev_span()),
        }))
    }

    fn parse_expr_or_assign(&mut self) -> Option<Stmt> {
        let start = self.current_span();
        let expr = self.parse_expr();
        if let Some(op) = self.parse_assign_op() {
            let value = self.parse_expr();
            self.expect_semi();
            Some(Stmt::Assign(AssignStmt {
                target: expr,
                op,
                value,
                span: start.merge(self.prev_span()),
            }))
        } else {
            self.expect_semi();
            Some(Stmt::Expr(ExprStmt {
                expr,
                span: start.merge(self.prev_span()),
            }))
        }
    }

    fn parse_assign_op(&mut self) -> Option<AssignOp> {
        let op = match self.peek_kind() {
            TokenKind::Eq => AssignOp::Assign,
            TokenKind::PlusEq => AssignOp::AddAssign,
            TokenKind::MinusEq => AssignOp::SubAssign,
            TokenKind::StarEq => AssignOp::MulAssign,
            TokenKind::SlashEq => AssignOp::DivAssign,
            TokenKind::PercentEq => AssignOp::RemAssign,
            _ => return None,
        };
        self.bump();
        Some(op)
    }

    fn parse_condition(&mut self, construct: &str) -> Expr {
        let expected = format!("expected `(` after `{construct}`");
        self.expect(TokenKind::LParen, "E2009", &expected);
        let old = self.allow_struct_literals;
        self.allow_struct_literals = false;
        let condition = self.parse_expr();
        self.allow_struct_literals = old;
        self.expect(TokenKind::RParen, "E2005", "expected `)` after condition");
        condition
    }

    // ---------------------------------------------------------------------
    // Patterns
    // ---------------------------------------------------------------------

    fn parse_pattern(&mut self) -> Pattern {
        let start = self.current_span();
        match self.peek_kind() {
            TokenKind::IntLit
            | TokenKind::FloatLit
            | TokenKind::StrLit
            | TokenKind::CharLit
            | TokenKind::KwTrue
            | TokenKind::KwFalse => {
                let token = self.bump();
                let kind = match token.kind {
                    TokenKind::IntLit => ExprKind::Int(token.text.clone()),
                    TokenKind::FloatLit => ExprKind::Float(token.text.clone()),
                    TokenKind::StrLit => ExprKind::Str(token.text.clone()),
                    TokenKind::CharLit => ExprKind::Char(token.text.chars().next().unwrap_or('\0')),
                    TokenKind::KwTrue => ExprKind::Bool(true),
                    TokenKind::KwFalse => ExprKind::Bool(false),
                    _ => unreachable!(),
                };
                Pattern {
                    kind: PatternKind::Literal(Expr {
                        kind,
                        span: token.span,
                    }),
                    span: token.span,
                }
            }
            TokenKind::Underscore => {
                let token = self.bump();
                Pattern {
                    kind: PatternKind::Wildcard,
                    span: token.span,
                }
            }
            TokenKind::KwNone => {
                let token = self.bump();
                Pattern {
                    kind: PatternKind::None,
                    span: token.span,
                }
            }
            TokenKind::KwSome | TokenKind::KwOk | TokenKind::KwErr | TokenKind::Ident => {
                let token = self.bump();
                let name = Ident::new(token.text, token.span);
                let args = if self.eat(TokenKind::LParen).is_some() {
                    let mut args = Vec::new();
                    if !self.check(TokenKind::RParen) {
                        loop {
                            let before = self.pos;
                            args.push(self.parse_pattern());
                            if self.pos == before {
                                self.bump();
                                break;
                            }
                            if self.eat(TokenKind::Comma).is_none() {
                                break;
                            }
                            if self.check(TokenKind::RParen) {
                                break;
                            }
                        }
                    }
                    self.expect(TokenKind::RParen, "E2005", "expected `)` after pattern");
                    Some(args)
                } else {
                    None
                };
                Pattern {
                    kind: PatternKind::Variant { name, args },
                    span: start.merge(self.prev_span()),
                }
            }
            _ => {
                let found = self.found();
                self.error("E2007", format!("expected pattern, found {found}"));
                Pattern {
                    kind: PatternKind::Error,
                    span: start,
                }
            }
        }
    }

    // ---------------------------------------------------------------------
    // Expressions
    // ---------------------------------------------------------------------

    pub fn parse_expr(&mut self) -> Expr {
        self.parse_logic_or()
    }

    fn parse_logic_or(&mut self) -> Expr {
        let mut left = self.parse_logic_and();
        while self.check(TokenKind::PipePipe) {
            self.bump();
            let right = self.parse_logic_and();
            left = binary_expr(left, BinaryOp::Or, right);
        }
        left
    }

    fn parse_logic_and(&mut self) -> Expr {
        let mut left = self.parse_equality();
        while self.check(TokenKind::AmpAmp) {
            self.bump();
            let right = self.parse_equality();
            left = binary_expr(left, BinaryOp::And, right);
        }
        left
    }

    fn parse_equality(&mut self) -> Expr {
        let mut left = self.parse_compare();
        let mut seen = false;
        loop {
            let op = match self.peek_kind() {
                TokenKind::EqEq => BinaryOp::Eq,
                TokenKind::BangEq => BinaryOp::Ne,
                _ => break,
            };
            if seen {
                self.error(
                    "E2011",
                    "comparison operators cannot be chained; use parentheses",
                );
            }
            seen = true;
            self.bump();
            let right = self.parse_compare();
            left = binary_expr(left, op, right);
        }
        left
    }

    fn parse_compare(&mut self) -> Expr {
        let mut left = self.parse_bit_or();
        let mut seen = false;
        loop {
            let op = match self.peek_kind() {
                TokenKind::Lt => BinaryOp::Lt,
                TokenKind::LtEq => BinaryOp::Le,
                TokenKind::Gt => BinaryOp::Gt,
                TokenKind::GtEq => BinaryOp::Ge,
                _ => break,
            };
            if seen {
                self.error(
                    "E2011",
                    "comparison operators cannot be chained; use parentheses",
                );
            }
            seen = true;
            self.bump();
            let right = self.parse_bit_or();
            left = binary_expr(left, op, right);
        }
        left
    }

    fn parse_bit_or(&mut self) -> Expr {
        let mut left = self.parse_bit_xor();
        while self.check(TokenKind::Pipe) {
            self.bump();
            let right = self.parse_bit_xor();
            left = binary_expr(left, BinaryOp::BitOr, right);
        }
        left
    }

    fn parse_bit_xor(&mut self) -> Expr {
        let mut left = self.parse_bit_and();
        while self.check(TokenKind::Caret) {
            self.bump();
            let right = self.parse_bit_and();
            left = binary_expr(left, BinaryOp::BitXor, right);
        }
        left
    }

    fn parse_bit_and(&mut self) -> Expr {
        let mut left = self.parse_shift();
        while self.check(TokenKind::Amp) {
            self.bump();
            let right = self.parse_shift();
            left = binary_expr(left, BinaryOp::BitAnd, right);
        }
        left
    }

    fn parse_shift(&mut self) -> Expr {
        let mut left = self.parse_additive();
        loop {
            let op = match self.peek_kind() {
                TokenKind::Shl => BinaryOp::Shl,
                TokenKind::Shr => BinaryOp::Shr,
                _ => break,
            };
            self.bump();
            let right = self.parse_additive();
            left = binary_expr(left, op, right);
        }
        left
    }

    fn parse_additive(&mut self) -> Expr {
        let mut left = self.parse_multiplicative();
        loop {
            let op = match self.peek_kind() {
                TokenKind::Plus => BinaryOp::Add,
                TokenKind::Minus => BinaryOp::Sub,
                _ => break,
            };
            self.bump();
            let right = self.parse_multiplicative();
            left = binary_expr(left, op, right);
        }
        left
    }

    fn parse_multiplicative(&mut self) -> Expr {
        let mut left = self.parse_cast();
        loop {
            let op = match self.peek_kind() {
                TokenKind::Star => BinaryOp::Mul,
                TokenKind::Slash => BinaryOp::Div,
                TokenKind::Percent => BinaryOp::Rem,
                _ => break,
            };
            self.bump();
            let right = self.parse_cast();
            left = binary_expr(left, op, right);
        }
        left
    }

    fn parse_cast(&mut self) -> Expr {
        let mut expr = self.parse_unary();
        loop {
            let unchecked = if self.check(TokenKind::KwAs) {
                self.bump();
                false
            } else if self.check(TokenKind::AsBang) {
                self.bump();
                true
            } else {
                break;
            };
            let ty = self.parse_type();
            let span = expr.span.merge(ty.span);
            expr = Expr {
                kind: ExprKind::Cast {
                    expr: Box::new(expr),
                    ty,
                    unchecked,
                },
                span,
            };
        }
        expr
    }

    fn parse_unary(&mut self) -> Expr {
        let start = self.current_span();
        let op = match self.peek_kind() {
            TokenKind::Minus => Some(UnaryOp::Neg),
            TokenKind::Plus => Some(UnaryOp::Pos),
            TokenKind::Bang => Some(UnaryOp::Not),
            TokenKind::Tilde => Some(UnaryOp::BitNot),
            TokenKind::Amp => {
                self.bump();
                let mutable = self.eat(TokenKind::KwVar).is_some();
                let operand = self.parse_unary();
                return Expr {
                    kind: ExprKind::Unary {
                        op: UnaryOp::Ref { mutable },
                        operand: Box::new(operand),
                    },
                    span: start.merge(self.prev_span()),
                };
            }
            _ => None,
        };

        match op {
            Some(op) => {
                self.bump();
                let operand = self.parse_unary();
                Expr {
                    kind: ExprKind::Unary {
                        op,
                        operand: Box::new(operand),
                    },
                    span: start.merge(self.prev_span()),
                }
            }
            None => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> Expr {
        let mut expr = self.parse_primary();
        loop {
            match self.peek_kind() {
                TokenKind::Dot => {
                    self.bump();
                    let Some(field) = self.expect_ident("expected field or method name after `.`")
                    else {
                        break;
                    };
                    if self.check(TokenKind::LParen) {
                        let args = self.parse_call_args();
                        let span = expr.span.merge(self.prev_span());
                        expr = Expr {
                            kind: ExprKind::MethodCall {
                                receiver: Box::new(expr),
                                method: field,
                                args,
                            },
                            span,
                        };
                    } else {
                        let span = expr.span.merge(field.span);
                        expr = Expr {
                            kind: ExprKind::Field {
                                receiver: Box::new(expr),
                                field,
                            },
                            span,
                        };
                    }
                }
                TokenKind::LBracket => {
                    self.bump();
                    let index = self.parse_expr();
                    self.expect(TokenKind::RBracket, "E2007", "expected `]` after index");
                    let span = expr.span.merge(self.prev_span());
                    expr = Expr {
                        kind: ExprKind::Index {
                            target: Box::new(expr),
                            index: Box::new(index),
                        },
                        span,
                    };
                }
                TokenKind::LParen => {
                    let args = self.parse_call_args();
                    let span = expr.span.merge(self.prev_span());
                    expr = Expr {
                        kind: ExprKind::Call {
                            callee: Box::new(expr),
                            args,
                        },
                        span,
                    };
                }
                TokenKind::Question => {
                    self.bump();
                    let span = expr.span.merge(self.prev_span());
                    expr = Expr {
                        kind: ExprKind::Try(Box::new(expr)),
                        span,
                    };
                    // `?` may not be chained (§4.10).
                    break;
                }
                _ => break,
            }
        }
        expr
    }

    fn parse_call_args(&mut self) -> Vec<Expr> {
        self.expect(TokenKind::LParen, "E2004", "expected `(`");
        let mut args = Vec::new();
        if !self.check(TokenKind::RParen) {
            loop {
                let before = self.pos;
                args.push(self.parse_expr());
                if self.pos == before {
                    self.bump();
                    break;
                }
                if self.eat(TokenKind::Comma).is_none() {
                    break;
                }
                if self.check(TokenKind::RParen) {
                    break;
                }
            }
        }
        self.expect(TokenKind::RParen, "E2005", "expected `)` after arguments");
        args
    }

    fn parse_primary(&mut self) -> Expr {
        let start = self.current_span();
        match self.peek_kind() {
            TokenKind::IntLit => {
                let token = self.bump();
                Expr {
                    kind: ExprKind::Int(token.text),
                    span: token.span,
                }
            }
            TokenKind::FloatLit => {
                let token = self.bump();
                Expr {
                    kind: ExprKind::Float(token.text),
                    span: token.span,
                }
            }
            TokenKind::StrLit => {
                let token = self.bump();
                Expr {
                    kind: ExprKind::Str(token.text),
                    span: token.span,
                }
            }
            TokenKind::CharLit => {
                let token = self.bump();
                Expr {
                    kind: ExprKind::Char(token.text.chars().next().unwrap_or('\0')),
                    span: token.span,
                }
            }
            TokenKind::KwTrue => {
                let token = self.bump();
                Expr {
                    kind: ExprKind::Bool(true),
                    span: token.span,
                }
            }
            TokenKind::KwFalse => {
                let token = self.bump();
                Expr {
                    kind: ExprKind::Bool(false),
                    span: token.span,
                }
            }
            TokenKind::KwNone => {
                let token = self.bump();
                Expr {
                    kind: ExprKind::None,
                    span: token.span,
                }
            }
            TokenKind::KwSelf => {
                let token = self.bump();
                Expr {
                    kind: ExprKind::SelfExpr,
                    span: token.span,
                }
            }
            TokenKind::LParen => {
                self.bump();
                if self.check(TokenKind::RParen) {
                    let end = self.bump().span;
                    Expr {
                        kind: ExprKind::Unit,
                        span: start.merge(end),
                    }
                } else {
                    let inner = self.parse_expr();
                    self.expect(TokenKind::RParen, "E2005", "expected `)`");
                    Expr {
                        kind: ExprKind::Paren(Box::new(inner)),
                        span: start.merge(self.prev_span()),
                    }
                }
            }
            TokenKind::LBracket => {
                self.bump();
                if self.check(TokenKind::RBracket) {
                    let end = self.bump().span;
                    return Expr {
                        kind: ExprKind::Array(Vec::new()),
                        span: start.merge(end),
                    };
                }
                let first = self.parse_expr();
                if self.eat(TokenKind::Semi).is_some() {
                    let len = self.parse_expr();
                    self.expect(
                        TokenKind::RBracket,
                        "E2007",
                        "expected `]` after array repeat",
                    );
                    return Expr {
                        kind: ExprKind::ArrayRepeat {
                            elem: Box::new(first),
                            len: Box::new(len),
                        },
                        span: start.merge(self.prev_span()),
                    };
                }
                let mut elems = vec![first];
                while self.eat(TokenKind::Comma).is_some() {
                    if self.check(TokenKind::RBracket) {
                        break;
                    }
                    elems.push(self.parse_expr());
                }
                self.expect(
                    TokenKind::RBracket,
                    "E2007",
                    "expected `]` after array literal",
                );
                Expr {
                    kind: ExprKind::Array(elems),
                    span: start.merge(self.prev_span()),
                }
            }
            TokenKind::KwSome | TokenKind::KwOk | TokenKind::KwErr => {
                let token = self.bump();
                let name = Ident::new(token.text.clone(), token.span);
                let path = Path {
                    segments: vec![name],
                    span: token.span,
                };
                if self.check(TokenKind::LParen) {
                    let args = self.parse_call_args();
                    let callee = Expr {
                        kind: ExprKind::Path(path),
                        span: token.span,
                    };
                    Expr {
                        kind: ExprKind::Call {
                            callee: Box::new(callee),
                            args,
                        },
                        span: start.merge(self.prev_span()),
                    }
                } else {
                    self.error(
                        "E2004",
                        format!("expected `(` after `{}` constructor", token.text),
                    );
                    Expr {
                        kind: ExprKind::Path(path),
                        span: token.span,
                    }
                }
            }
            TokenKind::KwFn => {
                self.bump();
                let params = self.parse_param_list();
                self.expect(
                    TokenKind::Arrow,
                    "E2007",
                    "lambda must declare an explicit return type after `->`",
                );
                let ret = self.parse_type();
                let body = self.parse_block();
                Expr {
                    kind: ExprKind::Lambda { params, ret, body },
                    span: start.merge(self.prev_span()),
                }
            }
            TokenKind::KwUnsafe => {
                self.bump();
                let block = self.parse_block();
                Expr {
                    kind: ExprKind::UnsafeBlock(block),
                    span: start.merge(self.prev_span()),
                }
            }
            TokenKind::Ident => {
                let Some(path) = self.parse_path() else {
                    return Expr {
                        kind: ExprKind::Error,
                        span: start,
                    };
                };
                if self.allow_struct_literals && self.check(TokenKind::LBrace) {
                    let fields = self.parse_struct_literal_fields();
                    Expr {
                        kind: ExprKind::StructLiteral { ty: path, fields },
                        span: start.merge(self.prev_span()),
                    }
                } else {
                    Expr {
                        kind: ExprKind::Path(path),
                        span: start.merge(self.prev_span()),
                    }
                }
            }
            _ => {
                let found = self.found();
                self.error("E2007", format!("expected expression, found {found}"));
                Expr {
                    kind: ExprKind::Error,
                    span: start,
                }
            }
        }
    }

    fn parse_struct_literal_fields(&mut self) -> Vec<FieldInit> {
        self.expect(TokenKind::LBrace, "E2002", "expected `{` in struct literal");
        let mut fields = Vec::new();
        while let Some(name) = self.expect_ident("expected field name in struct literal") {
            self.expect(TokenKind::Colon, "E2002", "expected `:` after field name");
            let value = self.parse_expr();
            fields.push(FieldInit { name, value });
            if self.eat(TokenKind::Comma).is_none() {
                break;
            }
            if self.check(TokenKind::RBrace) {
                break;
            }
        }
        self.expect(
            TokenKind::RBrace,
            "E2003",
            "expected `}` to close struct literal",
        );
        fields
    }

    // ---------------------------------------------------------------------
    // Types
    // ---------------------------------------------------------------------

    pub fn parse_type(&mut self) -> TypeExpr {
        let start = self.current_span();
        let mut ty = match self.peek_kind() {
            TokenKind::LParen => {
                self.bump();
                self.expect(TokenKind::RParen, "E2005", "expected `)` in unit type");
                TypeExpr {
                    kind: TypeExprKind::Unit,
                    span: start.merge(self.prev_span()),
                }
            }
            TokenKind::LBracket => {
                self.bump();
                let elem = self.parse_type();
                let len = if self.eat(TokenKind::Semi).is_some() {
                    Some(Box::new(self.parse_expr()))
                } else {
                    None
                };
                self.expect(TokenKind::RBracket, "E2007", "expected `]` in array type");
                TypeExpr {
                    kind: TypeExprKind::Array {
                        elem: Box::new(elem),
                        len,
                    },
                    span: start.merge(self.prev_span()),
                }
            }
            TokenKind::Amp => {
                self.bump();
                let mutable = self.eat(TokenKind::KwVar).is_some();
                let inner = self.parse_type();
                TypeExpr {
                    kind: TypeExprKind::Ref {
                        mutable,
                        ty: Box::new(inner),
                    },
                    span: start.merge(self.prev_span()),
                }
            }
            TokenKind::KwFn => {
                self.bump();
                self.expect(TokenKind::LParen, "E2004", "expected `(` in function type");
                let mut params = Vec::new();
                if !self.check(TokenKind::RParen) {
                    loop {
                        params.push(self.parse_type());
                        if self.eat(TokenKind::Comma).is_none() {
                            break;
                        }
                        if self.check(TokenKind::RParen) {
                            break;
                        }
                    }
                }
                self.expect(TokenKind::RParen, "E2005", "expected `)` in function type");
                self.expect(TokenKind::Arrow, "E2007", "expected `->` in function type");
                let ret = self.parse_type();
                TypeExpr {
                    kind: TypeExprKind::Fn {
                        params,
                        ret: Box::new(ret),
                    },
                    span: start.merge(self.prev_span()),
                }
            }
            TokenKind::Ident => {
                let path = self.parse_path().unwrap_or_else(|| Path {
                    segments: Vec::new(),
                    span: start,
                });
                let args = if self.check(TokenKind::Lt) {
                    self.parse_type_args()
                } else {
                    Vec::new()
                };
                TypeExpr {
                    kind: TypeExprKind::Path { path, args },
                    span: start.merge(self.prev_span()),
                }
            }
            _ => {
                let found = self.found();
                self.error("E2007", format!("expected type, found {found}"));
                TypeExpr {
                    kind: TypeExprKind::Error,
                    span: start,
                }
            }
        };

        while self.check(TokenKind::Question) {
            self.bump();
            ty = TypeExpr {
                kind: TypeExprKind::Option(Box::new(ty)),
                span: start.merge(self.prev_span()),
            };
        }
        ty
    }

    fn parse_type_args(&mut self) -> Vec<TypeExpr> {
        self.bump(); // <
        let mut args = Vec::new();
        if !self.check(TokenKind::Gt) && !self.check(TokenKind::Shr) {
            loop {
                args.push(self.parse_type());
                if self.eat(TokenKind::Comma).is_none() {
                    break;
                }
                if self.check(TokenKind::Gt) || self.check(TokenKind::Shr) {
                    break;
                }
            }
        }
        self.expect_gt("expected `>` to close generic arguments");
        args
    }

    fn expect_gt(&mut self, message: &str) -> bool {
        if self.check(TokenKind::Gt) {
            self.bump();
            return true;
        }
        if self.check(TokenKind::Shr) {
            // Split `>>` so nested generics such as `Map<String, [Int]>` parse.
            let token = self.tokens[self.pos].clone();
            self.tokens[self.pos] = Token::new(
                TokenKind::Gt,
                Span::new(token.span.start, token.span.start),
                ">",
            );
            self.tokens.insert(
                self.pos + 1,
                Token::new(
                    TokenKind::Gt,
                    Span::new(token.span.start, token.span.end),
                    ">",
                ),
            );
            self.bump();
            return true;
        }
        let found = self.found();
        self.error("E2007", format!("{message}, found {found}"));
        false
    }

    // ---------------------------------------------------------------------
    // Shared helpers
    // ---------------------------------------------------------------------

    fn parse_path(&mut self) -> Option<Path> {
        let first = self.expect_ident("expected identifier")?;
        let start = first.span;
        let mut segments = vec![first];
        while self.check(TokenKind::ColonColon) {
            self.bump();
            let segment = self.expect_ident("expected identifier after `::`")?;
            segments.push(segment);
        }
        Some(Path {
            segments,
            span: start.merge(self.prev_span()),
        })
    }
}

fn binary_expr(left: Expr, op: BinaryOp, right: Expr) -> Expr {
    let span = left.span.merge(right.span);
    Expr {
        kind: ExprKind::Binary {
            left: Box::new(left),
            op,
            right: Box::new(right),
        },
        span,
    }
}
