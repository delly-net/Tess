//! Tokens produced by the lexer.

use crate::span::Span;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenKind {
    // Literals and names.
    Ident,
    IntLit,
    FloatLit,
    StrLit,
    CharLit,

    // Keywords (33, per the language spec).
    KwImport,
    KwPub,
    KwConst,
    KwType,
    KwStruct,
    KwEnum,
    KwTrait,
    KwImpl,
    KwFn,
    KwLet,
    KwVar,
    KwReturn,
    KwIf,
    KwElse,
    KwWhile,
    KwFor,
    KwIn,
    KwMatch,
    KwCase,
    KwDefault,
    KwBreak,
    KwContinue,
    KwTrue,
    KwFalse,
    KwNone,
    KwSome,
    KwOk,
    KwErr,
    KwSelf,
    KwWhere,
    KwTest,
    KwUnsafe,
    KwAs,

    // Operators and punctuation.
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    EqEq,
    BangEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    AmpAmp,
    PipePipe,
    Bang,
    Amp,
    Pipe,
    Caret,
    Tilde,
    Shl,
    Shr,
    Eq,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,
    Arrow,
    FatArrow,
    ColonColon,
    Dot,
    DotDot,
    Comma,
    Semi,
    Colon,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Question,
    Underscore,

    /// `as!` — unchecked cast operator.
    AsBang,

    Eof,
}

impl TokenKind {
    pub fn is_keyword(self) -> bool {
        matches!(
            self,
            TokenKind::KwImport
                | TokenKind::KwPub
                | TokenKind::KwConst
                | TokenKind::KwType
                | TokenKind::KwStruct
                | TokenKind::KwEnum
                | TokenKind::KwTrait
                | TokenKind::KwImpl
                | TokenKind::KwFn
                | TokenKind::KwLet
                | TokenKind::KwVar
                | TokenKind::KwReturn
                | TokenKind::KwIf
                | TokenKind::KwElse
                | TokenKind::KwWhile
                | TokenKind::KwFor
                | TokenKind::KwIn
                | TokenKind::KwMatch
                | TokenKind::KwCase
                | TokenKind::KwDefault
                | TokenKind::KwBreak
                | TokenKind::KwContinue
                | TokenKind::KwTrue
                | TokenKind::KwFalse
                | TokenKind::KwNone
                | TokenKind::KwSome
                | TokenKind::KwOk
                | TokenKind::KwErr
                | TokenKind::KwSelf
                | TokenKind::KwWhere
                | TokenKind::KwTest
                | TokenKind::KwUnsafe
                | TokenKind::KwAs
        )
    }

    pub fn describe(self) -> &'static str {
        match self {
            TokenKind::Ident => "identifier",
            TokenKind::IntLit => "integer literal",
            TokenKind::FloatLit => "float literal",
            TokenKind::StrLit => "string literal",
            TokenKind::CharLit => "character literal",
            TokenKind::Eof => "end of file",
            _ => "token",
        }
    }
}

/// Maps an identifier-shaped lexeme to its keyword token, if any.
pub fn keyword(text: &str) -> Option<TokenKind> {
    Some(match text {
        "import" => TokenKind::KwImport,
        "pub" => TokenKind::KwPub,
        "const" => TokenKind::KwConst,
        "type" => TokenKind::KwType,
        "struct" => TokenKind::KwStruct,
        "enum" => TokenKind::KwEnum,
        "trait" => TokenKind::KwTrait,
        "impl" => TokenKind::KwImpl,
        "fn" => TokenKind::KwFn,
        "let" => TokenKind::KwLet,
        "var" => TokenKind::KwVar,
        "return" => TokenKind::KwReturn,
        "if" => TokenKind::KwIf,
        "else" => TokenKind::KwElse,
        "while" => TokenKind::KwWhile,
        "for" => TokenKind::KwFor,
        "in" => TokenKind::KwIn,
        "match" => TokenKind::KwMatch,
        "case" => TokenKind::KwCase,
        "default" => TokenKind::KwDefault,
        "break" => TokenKind::KwBreak,
        "continue" => TokenKind::KwContinue,
        "true" => TokenKind::KwTrue,
        "false" => TokenKind::KwFalse,
        "none" => TokenKind::KwNone,
        "some" => TokenKind::KwSome,
        "ok" => TokenKind::KwOk,
        "err" => TokenKind::KwErr,
        "self" => TokenKind::KwSelf,
        "where" => TokenKind::KwWhere,
        "test" => TokenKind::KwTest,
        "unsafe" => TokenKind::KwUnsafe,
        "as" => TokenKind::KwAs,
        _ => return None,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
    /// Lexeme text. For string/char literals this is the decoded value.
    pub text: String,
}

impl Token {
    pub fn new(kind: TokenKind, span: Span, text: impl Into<String>) -> Self {
        Self {
            kind,
            span,
            text: text.into(),
        }
    }
}
