//! Lexer for Tess (§3 of the specification).
//!
//! The lexer is total: it always produces an `Eof` token, reports lexical
//! errors as `E1xxx` diagnostics, and keeps scanning after an error so that a
//! single run can report multiple problems.

use crate::diagnostic::Diagnostic;
use crate::span::{Pos, Span};
use crate::token::{keyword, Token, TokenKind};

/// A comment captured while lexing.
///
/// Line comments keep their `//` prefix; block comments keep both delimiters.
/// Documentation comments are marked by `is_doc` (`///` and `/**`).
#[derive(Debug, Clone, PartialEq)]
pub struct Comment {
    pub span: Span,
    pub text: String,
    pub is_block: bool,
    pub is_doc: bool,
}

pub fn lex(source: &str) -> (Vec<Token>, Vec<Diagnostic>) {
    let (tokens, _comments, diagnostics) = lex_with_trivia(source);
    (tokens, diagnostics)
}

/// Lex a source file whose character offsets start at `offset_base`.
///
/// The module loader parses every file in a program with a disjoint offset
/// base so spans from different files never collide inside the merged program
/// (the expression type table is keyed by offsets). Line and column numbers
/// still start at 1 for the file, so diagnostics can be rendered directly
/// after subtracting `offset_base`.
pub fn lex_with_offset(source: &str, offset_base: usize) -> (Vec<Token>, Vec<Diagnostic>) {
    let (tokens, _comments, diagnostics) = lex_trivia_with_offset(source, offset_base);
    (tokens, diagnostics)
}

/// Like [`lex`], but also returns the comments that were skipped as trivia.
pub fn lex_with_trivia(source: &str) -> (Vec<Token>, Vec<Comment>, Vec<Diagnostic>) {
    lex_trivia_with_offset(source, 0)
}

fn lex_trivia_with_offset(
    source: &str,
    offset_base: usize,
) -> (Vec<Token>, Vec<Comment>, Vec<Diagnostic>) {
    let chars: Vec<char> = source.chars().collect();
    let mut lexer = Lexer::new(chars, offset_base);
    lexer.run();
    (lexer.tokens, lexer.comments, lexer.diagnostics)
}

struct Lexer {
    chars: Vec<char>,
    index: usize,
    offset_base: usize,
    line: u32,
    column: u32,
    tokens: Vec<Token>,
    comments: Vec<Comment>,
    diagnostics: Vec<Diagnostic>,
}

impl Lexer {
    fn new(chars: Vec<char>, offset_base: usize) -> Self {
        Self {
            chars,
            index: 0,
            offset_base,
            line: 1,
            column: 1,
            tokens: Vec::new(),
            comments: Vec::new(),
            diagnostics: Vec::new(),
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.index).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.chars.get(self.index + offset).copied()
    }

    fn pos(&self) -> Pos {
        Pos::new(self.index + self.offset_base, self.line, self.column)
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.index += 1;
        if ch == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(ch)
    }

    fn eat_char(&mut self, expected: char) -> bool {
        if self.peek() == Some(expected) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn push(&mut self, kind: TokenKind, span: Span, text: impl Into<String>) {
        self.tokens.push(Token::new(kind, span, text));
    }

    fn error(&mut self, span: Span, code: &'static str, message: impl Into<String>) {
        self.diagnostics
            .push(Diagnostic::error(code, message, span));
    }

    fn run(&mut self) {
        loop {
            self.skip_trivia();
            let start = self.pos();
            let Some(ch) = self.peek() else {
                self.push(TokenKind::Eof, Span::point(start), "");
                return;
            };

            if ch == 'r' && self.peek_at(1) == Some('"') {
                self.lex_raw_string(start);
            } else if ch.is_ascii_alphabetic() || ch == '_' {
                self.lex_ident(start);
            } else if ch.is_ascii_digit() {
                self.lex_number(start);
            } else if ch == '"' {
                self.lex_string(start);
            } else if ch == '\'' {
                self.lex_char(start);
            } else {
                self.lex_operator(start);
            }
        }
    }

    fn skip_trivia(&mut self) {
        loop {
            match self.peek() {
                Some(ch) if ch.is_whitespace() => {
                    self.bump();
                }
                Some('/') if self.peek_at(1) == Some('/') => {
                    let start = self.pos();
                    while let Some(ch) = self.peek() {
                        if ch == '\n' {
                            break;
                        }
                        self.bump();
                    }
                    let text: String = self.chars[start.offset - self.offset_base..self.index]
                        .iter()
                        .collect();
                    let is_doc = text.starts_with("///") && !text.starts_with("////");
                    self.comments.push(Comment {
                        span: span_between(start, self.pos()),
                        text,
                        is_block: false,
                        is_doc,
                    });
                }
                Some('/') if self.peek_at(1) == Some('*') => {
                    self.skip_block_comment();
                }
                _ => break,
            }
        }
    }

    fn skip_block_comment(&mut self) {
        let start = self.pos();
        self.bump();
        self.bump();
        let mut depth = 1usize;
        while depth > 0 {
            match (self.peek(), self.peek_at(1)) {
                (None, _) => {
                    self.record_block_comment(start);
                    self.error(
                        span_between(start, self.pos()),
                        "E1006",
                        "unterminated block comment",
                    );
                    return;
                }
                (Some('/'), Some('*')) => {
                    self.bump();
                    self.bump();
                    depth += 1;
                }
                (Some('*'), Some('/')) => {
                    self.bump();
                    self.bump();
                    depth -= 1;
                }
                _ => {
                    self.bump();
                }
            }
        }
        self.record_block_comment(start);
    }

    fn record_block_comment(&mut self, start: Pos) {
        let end = self.pos();
        let text: String = self.chars
            [start.offset - self.offset_base..end.offset - self.offset_base]
            .iter()
            .collect();
        let is_doc = text.starts_with("/**");
        self.comments.push(Comment {
            span: span_between(start, end),
            text,
            is_block: true,
            is_doc,
        });
    }

    fn lex_ident(&mut self, start: Pos) {
        while let Some(ch) = self.peek() {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                self.bump();
            } else {
                break;
            }
        }
        let text: String = self.chars[start.offset - self.offset_base..self.index]
            .iter()
            .collect();
        let span = span_between(start, self.pos());

        if text == "_" {
            self.push(TokenKind::Underscore, span, text);
            return;
        }

        if text == "as" && self.peek() == Some('!') {
            self.bump();
            let span = span_between(start, self.pos());
            self.push(TokenKind::AsBang, span, "as!");
            return;
        }

        let kind = keyword(&text).unwrap_or(TokenKind::Ident);
        self.push(kind, span, text);
    }

    fn lex_number(&mut self, start: Pos) {
        let mut is_float = false;

        if self.peek() == Some('0') {
            let base = match self.peek_at(1) {
                Some('x') | Some('X') => Some(16u32),
                Some('b') | Some('B') => Some(2),
                Some('o') | Some('O') => Some(8),
                _ => None,
            };
            if let Some(base) = base {
                self.bump();
                self.bump();
                let mut digits = 0usize;
                while let Some(ch) = self.peek() {
                    if ch == '_' {
                        self.bump();
                    } else if ch.is_digit(base) {
                        digits += 1;
                        self.bump();
                    } else if ch.is_ascii_digit() {
                        self.error(
                            span_between(start, self.pos()),
                            "E1004",
                            format!("invalid digit `{ch}` for base {base} integer literal"),
                        );
                        self.bump();
                    } else {
                        break;
                    }
                }
                if digits == 0 {
                    self.error(
                        span_between(start, self.pos()),
                        "E1004",
                        "expected at least one digit after base prefix",
                    );
                }
                let suffix = self.scan_suffix();
                if let Some(suffix) = suffix {
                    if !is_int_suffix(&suffix) {
                        self.error(
                            span_between(start, self.pos()),
                            "E1004",
                            format!("invalid integer literal suffix `{suffix}`"),
                        );
                    }
                }
                self.push(
                    TokenKind::IntLit,
                    span_between(start, self.pos()),
                    self.slice(start),
                );
                return;
            }
        }

        while let Some(ch) = self.peek() {
            if ch.is_ascii_digit() || ch == '_' {
                self.bump();
            } else {
                break;
            }
        }

        if self.peek() == Some('.') && self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) {
            is_float = true;
            self.bump();
            while let Some(ch) = self.peek() {
                if ch.is_ascii_digit() || ch == '_' {
                    self.bump();
                } else {
                    break;
                }
            }
        }

        if matches!(self.peek(), Some('e') | Some('E')) {
            is_float = true;
            self.bump();
            if matches!(self.peek(), Some('+') | Some('-')) {
                self.bump();
            }
            let mut digits = 0usize;
            while let Some(ch) = self.peek() {
                if ch.is_ascii_digit() {
                    digits += 1;
                    self.bump();
                } else if ch == '_' {
                    self.bump();
                } else {
                    break;
                }
            }
            if digits == 0 {
                self.error(
                    span_between(start, self.pos()),
                    "E1004",
                    "expected digits in float exponent",
                );
            }
        }

        let suffix = self.scan_suffix();
        if let Some(suffix) = suffix {
            let valid = if is_float {
                matches!(suffix.as_str(), "f32" | "f64")
            } else {
                is_int_suffix(&suffix)
            };
            if !valid {
                self.error(
                    span_between(start, self.pos()),
                    "E1004",
                    format!("invalid numeric literal suffix `{suffix}`"),
                );
            }
        }

        let kind = if is_float {
            TokenKind::FloatLit
        } else {
            TokenKind::IntLit
        };
        self.push(kind, span_between(start, self.pos()), self.slice(start));
    }

    fn scan_suffix(&mut self) -> Option<String> {
        if !matches!(self.peek(), Some(ch) if ch.is_ascii_alphabetic()) {
            return None;
        }
        let start = self.index;
        while let Some(ch) = self.peek() {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                self.bump();
            } else {
                break;
            }
        }
        Some(self.chars[start..self.index].iter().collect())
    }

    fn lex_raw_string(&mut self, start: Pos) {
        self.bump(); // r
        self.bump(); // "
        let content_start = self.index;
        let mut content_end = content_start;
        let mut terminated = false;
        while let Some(ch) = self.peek() {
            if ch == '"' {
                content_end = self.index;
                self.bump();
                terminated = true;
                break;
            }
            self.bump();
            content_end = self.index;
        }
        let value: String = self.chars[content_start..content_end].iter().collect();
        if !terminated {
            self.error(
                span_between(start, self.pos()),
                "E1009",
                "unterminated raw string literal",
            );
        }
        self.push(TokenKind::StrLit, span_between(start, self.pos()), value);
    }

    fn lex_string(&mut self, start: Pos) {
        self.bump(); // opening quote
        let mut value = String::new();
        let mut terminated = false;

        while let Some(ch) = self.peek() {
            match ch {
                '"' => {
                    self.bump();
                    terminated = true;
                    break;
                }
                '\\' => {
                    let escape_start = self.pos();
                    self.bump();
                    if let Some(decoded) = self.scan_escape(escape_start) {
                        value.push(decoded);
                    }
                }
                '\n' => {
                    // Strings are single-line: stop before the newline.
                    break;
                }
                _ => {
                    value.push(ch);
                    self.bump();
                }
            }
        }

        if !terminated {
            self.error(
                span_between(start, self.pos()),
                "E1002",
                "unterminated string literal",
            );
        }
        self.push(TokenKind::StrLit, span_between(start, self.pos()), value);
    }

    fn scan_escape(&mut self, escape_start: Pos) -> Option<char> {
        let ch = self.peek()?;
        if ch == 'u' {
            self.bump();
            if !self.eat_char('{') {
                self.error(
                    span_between(escape_start, self.pos()),
                    "E1003",
                    "expected `{` after `\\u`",
                );
                return None;
            }
            let mut hex = String::new();
            while let Some(h) = self.peek() {
                if h == '}' {
                    break;
                }
                if h.is_ascii_hexdigit() {
                    hex.push(h);
                    self.bump();
                } else {
                    self.bump();
                }
            }
            let closed = self.eat_char('}');
            if !closed {
                self.error(
                    span_between(escape_start, self.pos()),
                    "E1003",
                    "expected `}` to close `\\u{...}` escape",
                );
                return None;
            }
            match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                Some(decoded) => Some(decoded),
                None => {
                    self.error(
                        span_between(escape_start, self.pos()),
                        "E1003",
                        format!("invalid Unicode scalar value `{hex}`"),
                    );
                    None
                }
            }
        } else {
            self.bump();
            match ch {
                'n' => Some('\n'),
                'r' => Some('\r'),
                't' => Some('\t'),
                '\\' => Some('\\'),
                '"' => Some('"'),
                '\'' => Some('\''),
                '0' => Some('\0'),
                other => {
                    self.error(
                        span_between(escape_start, self.pos()),
                        "E1003",
                        format!("invalid escape sequence `\\{other}`"),
                    );
                    None
                }
            }
        }
    }

    fn lex_char(&mut self, start: Pos) {
        self.bump(); // opening quote
        let mut value: Option<char> = None;
        let mut had_escape_error = false;

        match self.peek() {
            Some('\\') => {
                let escape_start = self.pos();
                self.bump();
                value = self.scan_escape(escape_start);
                had_escape_error = value.is_none();
            }
            Some('\'') | None => {}
            Some(ch) => {
                value = Some(ch);
                self.bump();
            }
        }

        let mut closed = false;
        if self.peek() == Some('\'') {
            self.bump();
            closed = true;
        } else {
            // Consume the remainder of the malformed literal.
            while let Some(ch) = self.peek() {
                if ch == '\'' {
                    self.bump();
                    closed = true;
                    break;
                }
                if ch == '\n' {
                    break;
                }
                self.bump();
            }
        }

        if !closed {
            self.error(
                span_between(start, self.pos()),
                "E1005",
                "unterminated character literal",
            );
        } else if value.is_none() && !had_escape_error {
            self.error(
                span_between(start, self.pos()),
                "E1007",
                "character literal must contain exactly one Unicode scalar value",
            );
        }

        let text = value.map(|c| c.to_string()).unwrap_or_default();
        self.push(TokenKind::CharLit, span_between(start, self.pos()), text);
    }

    fn lex_operator(&mut self, start: Pos) {
        let ch = self.bump().expect("operator starts with a character");
        let kind = match ch {
            '+' => {
                if self.eat_char('=') {
                    TokenKind::PlusEq
                } else {
                    TokenKind::Plus
                }
            }
            '-' => {
                if self.eat_char('=') {
                    TokenKind::MinusEq
                } else if self.eat_char('>') {
                    TokenKind::Arrow
                } else {
                    TokenKind::Minus
                }
            }
            '*' => {
                if self.eat_char('=') {
                    TokenKind::StarEq
                } else {
                    TokenKind::Star
                }
            }
            '/' => {
                if self.eat_char('=') {
                    TokenKind::SlashEq
                } else {
                    TokenKind::Slash
                }
            }
            '%' => {
                if self.eat_char('=') {
                    TokenKind::PercentEq
                } else {
                    TokenKind::Percent
                }
            }
            '=' => {
                if self.eat_char('=') {
                    TokenKind::EqEq
                } else if self.eat_char('>') {
                    TokenKind::FatArrow
                } else {
                    TokenKind::Eq
                }
            }
            '!' => {
                if self.eat_char('=') {
                    TokenKind::BangEq
                } else {
                    TokenKind::Bang
                }
            }
            '<' => {
                if self.eat_char('=') {
                    TokenKind::LtEq
                } else if self.eat_char('<') {
                    TokenKind::Shl
                } else {
                    TokenKind::Lt
                }
            }
            '>' => {
                if self.eat_char('=') {
                    TokenKind::GtEq
                } else if self.eat_char('>') {
                    TokenKind::Shr
                } else {
                    TokenKind::Gt
                }
            }
            '&' => {
                if self.eat_char('&') {
                    TokenKind::AmpAmp
                } else {
                    TokenKind::Amp
                }
            }
            '|' => {
                if self.eat_char('|') {
                    TokenKind::PipePipe
                } else {
                    TokenKind::Pipe
                }
            }
            '^' => TokenKind::Caret,
            '~' => TokenKind::Tilde,
            ':' => {
                if self.eat_char(':') {
                    TokenKind::ColonColon
                } else {
                    TokenKind::Colon
                }
            }
            '.' => {
                if self.eat_char('.') {
                    TokenKind::DotDot
                } else {
                    TokenKind::Dot
                }
            }
            ',' => TokenKind::Comma,
            ';' => TokenKind::Semi,
            '(' => TokenKind::LParen,
            ')' => TokenKind::RParen,
            '[' => TokenKind::LBracket,
            ']' => TokenKind::RBracket,
            '{' => TokenKind::LBrace,
            '}' => TokenKind::RBrace,
            '?' => TokenKind::Question,
            other => {
                self.error(
                    span_between(start, self.pos()),
                    "E1001",
                    format!("unexpected character `{other}`"),
                );
                return;
            }
        };
        self.push(kind, span_between(start, self.pos()), self.slice(start));
    }

    fn slice(&self, start: Pos) -> String {
        self.chars[start.offset - self.offset_base..self.index]
            .iter()
            .collect()
    }
}

fn span_between(start: Pos, end: Pos) -> Span {
    Span::new(start, end)
}

fn is_int_suffix(suffix: &str) -> bool {
    matches!(
        suffix,
        "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(source: &str) -> Vec<TokenKind> {
        lex(source).0.into_iter().map(|t| t.kind).collect()
    }

    #[test]
    fn lexes_keywords_and_punctuation() {
        let ks = kinds("fn main() -> Unit { return; }");
        assert_eq!(
            ks,
            vec![
                TokenKind::KwFn,
                TokenKind::Ident,
                TokenKind::LParen,
                TokenKind::RParen,
                TokenKind::Arrow,
                TokenKind::Ident,
                TokenKind::LBrace,
                TokenKind::KwReturn,
                TokenKind::Semi,
                TokenKind::RBrace,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn lexes_numbers_and_suffixes() {
        let (tokens, diags) = lex("0xFFu64 0b1010 0o755 1_000_000 3.14 2.5f32 1.0e9 42u8 1..10");
        assert!(diags.is_empty(), "{diags:?}");
        let kinds: Vec<_> = tokens.iter().map(|t| t.kind).collect();
        assert_eq!(
            kinds,
            vec![
                TokenKind::IntLit,
                TokenKind::IntLit,
                TokenKind::IntLit,
                TokenKind::IntLit,
                TokenKind::FloatLit,
                TokenKind::FloatLit,
                TokenKind::FloatLit,
                TokenKind::IntLit,
                TokenKind::IntLit,
                TokenKind::DotDot,
                TokenKind::IntLit,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn lexes_strings_and_chars() {
        let (tokens, diags) = lex(r#""a\nb" r"C:\temp" 'x' '\n' "\u{1F600}""#);
        assert!(diags.is_empty(), "{diags:?}");
        assert_eq!(tokens[0].text, "a\nb");
        assert_eq!(tokens[1].text, r"C:\temp");
        assert_eq!(tokens[2].text, "x");
        assert_eq!(tokens[3].text, "\n");
        assert_eq!(tokens[4].text, "\u{1F600}");
    }

    #[test]
    fn skips_nested_comments() {
        let (tokens, diags) = lex("/* outer /* inner */ done */ fn");
        assert!(diags.is_empty(), "{diags:?}");
        assert_eq!(tokens[0].kind, TokenKind::KwFn);
    }

    #[test]
    fn reports_lexical_errors() {
        let (_, diags) = lex("@ \"unterminated");
        let codes: Vec<_> = diags.iter().map(|d| d.code).collect();
        assert!(codes.contains(&"E1001"), "{codes:?}");
        assert!(codes.contains(&"E1002"), "{codes:?}");
    }

    #[test]
    fn reports_invalid_base_digit() {
        let (_, diags) = lex("0b102");
        assert!(diags.iter().any(|d| d.code == "E1004"), "{diags:?}");
    }
}
