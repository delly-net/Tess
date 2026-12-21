//! Canonical source formatter (`tessrc fmt`).
//!
//! The formatter is token driven: the source is re-lexed with trivia, checked
//! for lexical/syntactic errors, and then whitespace is rewritten around the
//! merged token/comment stream. Token text (including every literal) is copied
//! byte-for-byte from the source, so formatting never changes semantics.
//!
//! The output is deterministic and idempotent: formatting it a second time
//! yields byte-identical text.

use crate::diagnostic::Diagnostic;
use crate::lexer::{self, Comment};
use crate::span::Span;
use crate::token::{Token, TokenKind};

/// Formats Tess source into its canonical form.
///
/// Returns the sorted lexical/syntactic diagnostics when the input cannot be
/// lexed or parsed (the formatter only rewrites syntactically valid code).
pub fn format_source(source: &str) -> Result<String, Vec<Diagnostic>> {
    let (tokens, comments, mut diagnostics) = lexer::lex_with_trivia(source);
    if !diagnostics.is_empty() {
        crate::sort_diagnostics(&mut diagnostics);
        return Err(diagnostics);
    }

    let outcome = crate::check_source(source);
    if crate::has_errors(&outcome) {
        return Err(outcome.diagnostics);
    }

    Ok(Formatter::new(source, &tokens, &comments).run())
}

// ---------------------------------------------------------------------------
// Formatting engine
// ---------------------------------------------------------------------------

/// What produced the currently pending line break.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Break {
    /// No line break is pending.
    None,
    /// A top-level/block-level `;`.
    Semi,
    /// A `{` that opens a non-empty block.
    BraceOpen,
    /// A `}`.
    BraceClose,
    /// A `,` inside a brace-delimited field/variant list.
    Comma,
    /// A comment that forces the following code onto a new line.
    CommentAfter,
}

#[derive(Debug, Clone, Copy)]
enum Delim {
    Paren,
    Bracket,
    Brace,
}

#[derive(Debug, Clone, Copy)]
enum ItemKind {
    Tok(usize),
    Comment(usize),
}

#[derive(Debug, Clone, Copy)]
struct Item {
    span: Span,
    kind: ItemKind,
}

struct Formatter<'a> {
    chars: Vec<char>,
    toks: Vec<&'a Token>,
    comments: &'a [Comment],
    items: Vec<Item>,
    /// `generic_open[i]` / `generic_close[i]` mark angle brackets that are part
    /// of a generic type application rather than comparison operators.
    generic_open: Vec<bool>,
    generic_close: Vec<bool>,

    out: String,
    indent: usize,
    line_start: bool,
    delims: Vec<Delim>,
    generic_depth: usize,
    pending: Break,

    prev_kind: Option<TokenKind>,
    prev_unary: bool,
    prev_generic_open: bool,
    prev_end_line: u32,
    prev_is_open_brace: bool,
    has_prev: bool,
    after_inline_comment: bool,
    /// Set when the most recent `{` was an empty block; the matching `}` must
    /// not change indentation or emit line breaks.
    collapse_next: bool,
}

impl<'a> Formatter<'a> {
    fn new(source: &str, tokens: &'a [Token], comments: &'a [Comment]) -> Self {
        let chars: Vec<char> = source.chars().collect();
        let toks: Vec<&Token> = tokens.iter().filter(|t| t.kind != TokenKind::Eof).collect();
        let (generic_open, generic_close) = compute_generics(&toks);

        let mut items = Vec::with_capacity(toks.len() + comments.len());
        for (i, tok) in toks.iter().enumerate() {
            items.push(Item {
                span: tok.span,
                kind: ItemKind::Tok(i),
            });
        }
        for (i, comment) in comments.iter().enumerate() {
            items.push(Item {
                span: comment.span,
                kind: ItemKind::Comment(i),
            });
        }
        items.sort_by_key(|item| item.span.start.offset);

        Self {
            chars,
            toks,
            comments,
            items,
            generic_open,
            generic_close,
            out: String::new(),
            indent: 0,
            line_start: true,
            delims: Vec::new(),
            generic_depth: 0,
            pending: Break::None,
            prev_kind: None,
            prev_unary: false,
            prev_generic_open: false,
            prev_end_line: 0,
            prev_is_open_brace: false,
            has_prev: false,
            after_inline_comment: false,
            collapse_next: false,
        }
    }

    fn run(mut self) -> String {
        for idx in 0..self.items.len() {
            match self.items[idx].kind {
                ItemKind::Tok(ti) => self.emit_token(idx, ti),
                ItemKind::Comment(ci) => self.emit_comment(idx, ci),
            }
        }

        while self.out.ends_with(' ') || self.out.ends_with('\n') {
            self.out.pop();
        }
        if !self.out.is_empty() {
            self.out.push('\n');
        }
        self.out
    }

    // -- low level output ---------------------------------------------------

    fn start_line(&mut self) {
        if self.line_start {
            for _ in 0..self.indent {
                self.out.push_str("    ");
            }
            self.line_start = false;
        }
    }

    fn push_text(&mut self, text: &str) {
        self.start_line();
        self.out.push_str(text);
    }

    fn space(&mut self) {
        if !self.line_start && !self.out.ends_with(' ') && !self.out.ends_with('\n') {
            self.out.push(' ');
        }
    }

    fn newline(&mut self) {
        while self.out.ends_with(' ') {
            self.out.pop();
        }
        if !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push('\n');
        }
        self.line_start = true;
    }

    fn blank_line(&mut self) {
        self.newline();
        if !self.out.is_empty() && !self.out.ends_with("\n\n") {
            self.out.push('\n');
        }
        self.line_start = true;
    }

    /// Preserves at most one blank line at block/top-level boundaries.
    fn maybe_blank(&mut self, start_line: u32) {
        if self.has_prev
            && start_line > self.prev_end_line + 1
            && self.generic_depth == 0
            && matches!(self.delims.last(), None | Some(Delim::Brace))
            && !self.prev_is_open_brace
        {
            self.blank_line();
        }
    }

    fn token_text(&self, ti: usize) -> String {
        let span = self.toks[ti].span;
        self.chars[span.start.offset..span.end.offset]
            .iter()
            .collect()
    }

    fn is_empty_block(&self, idx: usize) -> bool {
        matches!(
            self.items.get(idx + 1),
            Some(Item {
                kind: ItemKind::Tok(ti),
                ..
            }) if self.toks[*ti].kind == TokenKind::RBrace
        )
    }

    fn next_item_same_line(&self, idx: usize, end_line: u32) -> bool {
        self.items
            .get(idx + 1)
            .is_some_and(|next| next.span.start.line == end_line)
    }

    // -- spacing ------------------------------------------------------------

    fn needs_space(&self, cur: TokenKind, gen_open: bool, gen_close: bool) -> bool {
        // Angle brackets inside a generic type application are tight.
        if gen_open || gen_close || self.prev_generic_open {
            return false;
        }

        // Never a space before these.
        if matches!(
            cur,
            TokenKind::Comma
                | TokenKind::Semi
                | TokenKind::RParen
                | TokenKind::RBracket
                | TokenKind::RBrace
                | TokenKind::Dot
                | TokenKind::DotDot
                | TokenKind::ColonColon
                | TokenKind::Question
                | TokenKind::Colon
        ) {
            return false;
        }

        let Some(prev) = self.prev_kind else {
            return false;
        };

        // Never a space after these.
        if matches!(
            prev,
            TokenKind::LParen
                | TokenKind::LBracket
                | TokenKind::Dot
                | TokenKind::DotDot
                | TokenKind::ColonColon
        ) {
            return false;
        }

        // Unary prefix operators bind tightly to their operand (`&items`,
        // `!flag`, `-1`, `&var x`).
        if self.prev_unary {
            return false;
        }

        // A callee/path is not separated from its argument list.
        if cur == TokenKind::LParen {
            return !matches!(
                prev,
                TokenKind::Ident
                    | TokenKind::RParen
                    | TokenKind::RBracket
                    | TokenKind::Question
                    | TokenKind::Gt
                    | TokenKind::KwFn
                    | TokenKind::KwSome
                    | TokenKind::KwOk
                    | TokenKind::KwErr
                    | TokenKind::KwSelf
            );
        }

        // Indexing / array suffix binds to the value on its left.
        if cur == TokenKind::LBracket {
            return !matches!(
                prev,
                TokenKind::Ident
                    | TokenKind::RParen
                    | TokenKind::RBracket
                    | TokenKind::Question
                    | TokenKind::Gt
            );
        }

        true
    }

    // -- tokens -------------------------------------------------------------

    fn emit_token(&mut self, idx: usize, ti: usize) {
        let tok = self.toks[ti];
        let cur = tok.kind;
        let gen_open = self.generic_open[ti];
        let gen_close = self.generic_close[ti];
        let collapsing = self.collapse_next && cur == TokenKind::RBrace;

        // Closing braces dedent and pop their delimiter before the line is
        // written; empty blocks collapse and do neither.
        if cur == TokenKind::RBrace {
            self.delims.pop();
            if !collapsing {
                self.indent = self.indent.saturating_sub(1);
            }
        }

        let mut should_break = match self.pending {
            Break::None => false,
            Break::BraceClose if is_continuation(cur) => false,
            _ => true,
        };
        if cur == TokenKind::RBrace && !collapsing {
            should_break = true;
        }
        if collapsing {
            should_break = false;
        }

        if should_break && !self.line_start {
            self.newline();
        }

        if self.line_start && cur != TokenKind::RBrace && self.pending != Break::BraceOpen {
            self.maybe_blank(tok.span.start.line);
        }

        if !self.line_start {
            if self.after_inline_comment {
                self.after_inline_comment = false;
                if !is_tight_before(cur) {
                    self.space();
                }
            } else if self.needs_space(cur, gen_open, gen_close) {
                self.space();
            }
        }

        let text = self.token_text(ti);
        self.push_text(&text);

        if gen_open {
            self.generic_depth += 1;
        }
        if gen_close {
            let closing = if cur == TokenKind::Shr { 2 } else { 1 };
            self.generic_depth = self.generic_depth.saturating_sub(closing);
        }

        self.prev_unary = compute_unary(cur, self.prev_kind);

        match cur {
            TokenKind::LParen => {
                self.delims.push(Delim::Paren);
                self.pending = Break::None;
            }
            TokenKind::LBracket => {
                self.delims.push(Delim::Bracket);
                self.pending = Break::None;
            }
            TokenKind::LBrace => {
                self.delims.push(Delim::Brace);
                if self.is_empty_block(idx) {
                    self.collapse_next = true;
                    self.pending = Break::None;
                } else {
                    self.indent += 1;
                    self.pending = Break::BraceOpen;
                }
            }
            TokenKind::RParen | TokenKind::RBracket => {
                self.delims.pop();
                self.pending = Break::None;
            }
            TokenKind::RBrace => {
                self.collapse_next = false;
                self.pending = Break::BraceClose;
            }
            TokenKind::Semi => {
                self.pending = if self.generic_depth == 0
                    && matches!(self.delims.last(), None | Some(Delim::Brace))
                {
                    Break::Semi
                } else {
                    Break::None
                };
            }
            TokenKind::Comma => {
                // Struct/enum bodies and struct literals list one field per
                // line; argument lists, arrays and generic arguments stay
                // inline.
                self.pending = if self.generic_depth == 0
                    && matches!(self.delims.last(), Some(Delim::Brace))
                {
                    Break::Comma
                } else {
                    Break::None
                };
            }
            _ => {
                self.pending = Break::None;
            }
        }

        self.prev_kind = Some(cur);
        self.prev_generic_open = gen_open;
        self.prev_is_open_brace = cur == TokenKind::LBrace;
        self.prev_end_line = tok.span.end.line;
        self.has_prev = true;
    }

    // -- comments -----------------------------------------------------------

    fn emit_comment(&mut self, idx: usize, ci: usize) {
        let comments = self.comments;
        let comment = &comments[ci];
        let same_line = self.has_prev && comment.span.start.line == self.prev_end_line;

        if comment.is_block {
            let next_same_line = self.next_item_same_line(idx, comment.span.end.line);
            if same_line && !self.line_start && self.pending != Break::None {
                // Trailing comment after a structural break (`{`, `;`, `}`).
                self.space();
                self.push_text(&comment.text);
                self.pending = Break::CommentAfter;
            } else if same_line && !self.line_start && next_same_line && self.pending == Break::None
            {
                // Inline between two tokens: `a /* note */ b`.
                self.space();
                self.push_text(&comment.text);
                self.after_inline_comment = true;
            } else {
                self.own_line_comment(comment);
            }
        } else if same_line && !self.line_start {
            // Trailing line comment.
            self.space();
            self.push_text(&comment.text);
            self.newline();
            self.pending = Break::CommentAfter;
        } else {
            self.own_line_comment(comment);
        }

        self.prev_is_open_brace = false;
        self.prev_end_line = comment.span.end.line;
        self.has_prev = true;
    }

    fn own_line_comment(&mut self, comment: &Comment) {
        if !self.line_start {
            self.newline();
        }
        self.maybe_blank(comment.span.start.line);
        self.push_text(&comment.text);
        self.newline();
        self.pending = Break::CommentAfter;
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn is_tight_before(kind: TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Comma
            | TokenKind::Semi
            | TokenKind::RParen
            | TokenKind::RBracket
            | TokenKind::RBrace
            | TokenKind::Dot
            | TokenKind::DotDot
            | TokenKind::ColonColon
            | TokenKind::Question
            | TokenKind::Colon
    )
}

/// Tokens that may follow a `}` on the same line (continuations of the same
/// expression/statement rather than the start of a new one).
fn is_continuation(kind: TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::KwElse
            | TokenKind::Semi
            | TokenKind::Comma
            | TokenKind::RParen
            | TokenKind::RBracket
            | TokenKind::Dot
            | TokenKind::DotDot
            | TokenKind::Question
            | TokenKind::ColonColon
            | TokenKind::Plus
            | TokenKind::Minus
            | TokenKind::Star
            | TokenKind::Slash
            | TokenKind::Percent
            | TokenKind::EqEq
            | TokenKind::BangEq
            | TokenKind::Lt
            | TokenKind::LtEq
            | TokenKind::Gt
            | TokenKind::GtEq
            | TokenKind::AmpAmp
            | TokenKind::PipePipe
            | TokenKind::Amp
            | TokenKind::Pipe
            | TokenKind::Caret
            | TokenKind::Shl
            | TokenKind::Shr
            | TokenKind::Eq
            | TokenKind::PlusEq
            | TokenKind::MinusEq
            | TokenKind::StarEq
            | TokenKind::SlashEq
            | TokenKind::PercentEq
            | TokenKind::Arrow
            | TokenKind::FatArrow
            | TokenKind::KwAs
            | TokenKind::AsBang
    )
}

/// Unary `!`/`~` are always prefix; `-`/`&` are prefix only in operand
/// position.
fn compute_unary(cur: TokenKind, prev: Option<TokenKind>) -> bool {
    match cur {
        TokenKind::Bang | TokenKind::Tilde => true,
        TokenKind::Minus | TokenKind::Amp => match prev {
            None => true,
            Some(prev) => is_unary_predecessor(prev),
        },
        _ => false,
    }
}

fn is_unary_predecessor(kind: TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::LParen
            | TokenKind::LBracket
            | TokenKind::LBrace
            | TokenKind::Comma
            | TokenKind::Semi
            | TokenKind::Colon
            | TokenKind::KwReturn
            | TokenKind::KwCase
            | TokenKind::KwIn
            | TokenKind::KwLet
            | TokenKind::KwVar
            | TokenKind::KwElse
            | TokenKind::KwIf
            | TokenKind::KwWhile
            | TokenKind::KwFor
            | TokenKind::KwMatch
            | TokenKind::KwWhere
            | TokenKind::FatArrow
            | TokenKind::Arrow
            | TokenKind::Eq
            | TokenKind::PlusEq
            | TokenKind::MinusEq
            | TokenKind::StarEq
            | TokenKind::SlashEq
            | TokenKind::PercentEq
            | TokenKind::Plus
            | TokenKind::Minus
            | TokenKind::Star
            | TokenKind::Slash
            | TokenKind::Percent
            | TokenKind::EqEq
            | TokenKind::BangEq
            | TokenKind::Lt
            | TokenKind::LtEq
            | TokenKind::Gt
            | TokenKind::GtEq
            | TokenKind::AmpAmp
            | TokenKind::PipePipe
            | TokenKind::Amp
            | TokenKind::Pipe
            | TokenKind::Caret
            | TokenKind::Shl
            | TokenKind::Shr
            | TokenKind::Bang
            | TokenKind::Tilde
            | TokenKind::KwAs
            | TokenKind::AsBang
    )
}

// ---------------------------------------------------------------------------
// Generic `<...>` detection
// ---------------------------------------------------------------------------

fn compute_generics(toks: &[&Token]) -> (Vec<bool>, Vec<bool>) {
    let mut open = vec![false; toks.len()];
    let mut close = vec![false; toks.len()];
    for i in 0..toks.len() {
        if toks[i].kind != TokenKind::Lt {
            continue;
        }
        let Some(prev) = i.checked_sub(1).map(|j| toks[j].kind) else {
            continue;
        };
        if !matches!(prev, TokenKind::Ident | TokenKind::KwSelf) {
            continue;
        }
        if let Some(end) = match_generic(toks, i) {
            open[i] = true;
            close[end] = true;
        }
    }
    (open, close)
}

/// Finds the `>` (or `>>`) that closes the generic argument list opened at
/// `start`, requiring the enclosed tokens to look like types and the closing
/// token to be followed by a plausible follow-up.
fn match_generic(toks: &[&Token], start: usize) -> Option<usize> {
    let mut depth: i32 = 1;
    let mut brackets: i32 = 0;
    let mut i = start + 1;
    while i < toks.len() {
        let kind = toks[i].kind;
        match kind {
            TokenKind::Lt => depth += 1,
            TokenKind::Gt => {
                depth -= 1;
                if depth == 0 {
                    return follower_ok(toks.get(i + 1).map(|t| t.kind)).then_some(i);
                }
                if depth < 0 {
                    return None;
                }
            }
            TokenKind::Shr => {
                depth -= 2;
                if depth <= 0 {
                    return follower_ok(toks.get(i + 1).map(|t| t.kind)).then_some(i);
                }
            }
            TokenKind::LBracket => brackets += 1,
            TokenKind::RBracket => {
                if brackets == 0 {
                    return None;
                }
                brackets -= 1;
            }
            TokenKind::Ident
            | TokenKind::IntLit
            | TokenKind::Comma
            | TokenKind::ColonColon
            | TokenKind::Colon
            | TokenKind::Question
            | TokenKind::Amp
            | TokenKind::Plus
            | TokenKind::KwSelf
            | TokenKind::KwFn
            | TokenKind::Arrow
            | TokenKind::LParen
            | TokenKind::RParen => {}
            TokenKind::Semi if brackets > 0 => {}
            _ => return None,
        }
        i += 1;
    }
    None
}

fn follower_ok(next: Option<TokenKind>) -> bool {
    match next {
        None => true,
        Some(kind) => matches!(
            kind,
            TokenKind::RParen
                | TokenKind::RBracket
                | TokenKind::RBrace
                | TokenKind::Comma
                | TokenKind::Semi
                | TokenKind::Eq
                | TokenKind::LBrace
                | TokenKind::Arrow
                | TokenKind::KwWhere
                | TokenKind::Question
                | TokenKind::Gt
                | TokenKind::Shr
                | TokenKind::Plus
                | TokenKind::Colon
                | TokenKind::ColonColon
                | TokenKind::LParen
                | TokenKind::KwAs
                | TokenKind::Amp
        ),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(source: &str) -> String {
        format_source(source).expect("source should format")
    }

    #[test]
    fn formats_messy_input() {
        let source = "fn main(){let x=1+2;return;}";
        assert_eq!(
            fmt(source),
            "fn main() {\n    let x = 1 + 2;\n    return;\n}\n"
        );
    }

    #[test]
    fn formats_struct_and_fields() {
        let source = "struct Point{pub x:Int,pub y:Int}";
        assert_eq!(
            fmt(source),
            "struct Point {\n    pub x: Int,\n    pub y: Int\n}\n"
        );
    }

    #[test]
    fn preserves_line_and_block_comments() {
        let source = "// header\nfn main(){ // trailing\n/* block */ return;\n}";
        assert_eq!(
            fmt(source),
            "// header\nfn main() { // trailing\n    /* block */\n    return;\n}\n"
        );
    }

    #[test]
    fn keeps_inline_block_comments() {
        let source = "fn f(){let x=foo(a,/* c */b);return;}";
        assert_eq!(
            fmt(source),
            "fn f() {\n    let x = foo(a, /* c */ b);\n    return;\n}\n"
        );
    }

    #[test]
    fn generic_arguments_are_tight() {
        let source = "fn f(a:Vec<Int>,b:Bool)->Result<Unit,Error>{let c=a<b;return;}";
        assert_eq!(
            fmt(source),
            "fn f(a: Vec<Int>, b: Bool) -> Result<Unit, Error> {\n    let c = a < b;\n    return;\n}\n"
        );
    }

    #[test]
    fn nested_generics_are_tight() {
        let source = "type Nested=Result<Result<Int,Error>,Error>;";
        assert_eq!(
            fmt(source),
            "type Nested = Result<Result<Int, Error>, Error>;\n"
        );
    }

    #[test]
    fn comparison_operators_are_spaced() {
        let source = "fn f(){let good=x<=y&&y>=z;return;}";
        assert_eq!(
            fmt(source),
            "fn f() {\n    let good = x <= y && y >= z;\n    return;\n}\n"
        );
    }

    #[test]
    fn empty_blocks_collapse() {
        let source = "fn f(){if(true){}else{}}";
        assert_eq!(fmt(source), "fn f() {\n    if (true) {} else {}\n}\n");
    }

    #[test]
    fn else_stays_on_closing_brace_line() {
        let source = "fn f(){if(a){x();}else if(b){y();}else{z();}}";
        assert_eq!(
            fmt(source),
            "fn f() {\n    if (a) {\n        x();\n    } else if (b) {\n        y();\n    } else {\n        z();\n    }\n}\n"
        );
    }

    #[test]
    fn match_arms_and_indentation() {
        let source = "fn f(v:Int)->Int{match(v){case 0=>{return 1;}case _=>{return 2;}}}";
        assert_eq!(
            fmt(source),
            "fn f(v: Int) -> Int {\n    match (v) {\n        case 0 => {\n            return 1;\n        }\n        case _ => {\n            return 2;\n        }\n    }\n}\n"
        );
    }

    #[test]
    fn unary_operators_bind_tightly() {
        let source = "fn f(){let a=&items;let b=!flag;let c=-1;let d=a-b;let e=a&b;}";
        assert_eq!(
            fmt(source),
            "fn f() {\n    let a = &items;\n    let b = !flag;\n    let c = -1;\n    let d = a - b;\n    let e = a & b;\n}\n"
        );
    }

    #[test]
    fn array_repeat_semicolon_does_not_break() {
        let source = "fn f(){let zeros=[0;5];let t:[Int;3]=[1,2,3];return;}";
        assert_eq!(
            fmt(source),
            "fn f() {\n    let zeros = [0; 5];\n    let t: [Int; 3] = [1, 2, 3];\n    return;\n}\n"
        );
    }

    #[test]
    fn preserves_at_most_one_blank_line() {
        let source = "fn a(){return;}\n\n\n\nfn b(){return;}\n";
        assert_eq!(
            fmt(source),
            "fn a() {\n    return;\n}\n\nfn b() {\n    return;\n}\n"
        );
    }

    #[test]
    fn does_not_emit_leading_blank_lines() {
        let source = "\n\n\nfn a(){}";
        assert_eq!(fmt(source), "fn a() {}\n");
    }

    #[test]
    fn is_idempotent() {
        let source = "\n\n// top\nfn max<T: Ord>(a:T,b:T)->T where T:Add+Zero{\n\n\nif(a>b){return a;}else{return b;}\n}\n\nstruct S{pub var n:Int=0,pub tags:[String]}\nfn main(){let s=S{n:1};let r=foo(s,/* c */1);return;}\n";
        let once = fmt(source);
        let twice = fmt(&once);
        assert_eq!(once, twice, "formatter is not idempotent");
    }

    #[test]
    fn rejects_lexical_errors() {
        let err = format_source("fn f(){ @ }").expect_err("expected lexical error");
        assert!(err.iter().any(|d| d.code == "E1001"), "{err:?}");
    }

    #[test]
    fn rejects_syntax_errors() {
        let err = format_source("fn f(){ return }").expect_err("expected syntax error");
        assert!(!err.is_empty());
    }

    #[test]
    fn formats_ok_fixtures_and_stays_parseable() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ok");
        let mut checked = 0;
        for entry in std::fs::read_dir(dir).expect("fixtures directory") {
            let path = entry.expect("dir entry").path();
            if path.extension().and_then(|e| e.to_str()) != Some("tess") {
                continue;
            }
            let source = std::fs::read_to_string(&path).expect("read fixture");
            let once = format_source(&source)
                .unwrap_or_else(|diags| panic!("{} failed to format: {diags:?}", path.display()));
            let twice = format_source(&once).unwrap_or_else(|diags| {
                panic!("{} output failed to parse: {diags:?}", path.display())
            });
            assert_eq!(once, twice, "{} is not idempotent", path.display());
            checked += 1;
        }
        assert!(checked > 0, "no fixtures were checked");
    }
}
