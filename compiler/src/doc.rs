//! Documentation generator for `tessrc doc`.
//!
//! Documentation comments are `///` lines that sit immediately above a
//! declaration (a blank line in between breaks the association). The parser
//! discards comments, so this module re-reads the source lines and associates
//! them with declarations by line number.
//!
//! Declarations are rendered in source order, grouped into sections by kind.
//! `impl` blocks are *not* merged into the entry of their self type; instead
//! every `impl` is rendered as its own `### impl Type` entry in a
//! `## Implementations` section (after `## Traits`), listing each method's
//! signature and its own `///` documentation comment.

use crate::ast::{
    self, Decl, EnumDecl, FnDecl, FnSig, Generics, ImplDecl, ImportSource, Param, Path, StructDecl,
    TraitDecl, TypeExpr, TypeExprKind, Visibility, WhereClause,
};
use crate::diagnostic::{Diagnostic, Severity};

/// Output format for the generated documentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocFormat {
    Markdown,
    Html,
}

/// Generate documentation for `source`.
///
/// The source is lexed and parsed only; semantic checks are intentionally not
/// run so that documentation can be produced for programs that do not (yet)
/// type-check. If parsing produces any error diagnostic, those diagnostics are
/// returned sorted by source position.
pub fn generate(source: &str, module: &str, format: DocFormat) -> Result<String, Vec<Diagnostic>> {
    let outcome = crate::check_source(source);
    if outcome
        .diagnostics
        .iter()
        .any(|d| matches!(d.severity, Severity::Error))
    {
        let mut diagnostics = outcome.diagnostics;
        crate::sort_diagnostics(&mut diagnostics);
        return Err(diagnostics);
    }

    let lines: Vec<&str> = source.lines().collect();
    let items = collect_items(&outcome.program.decls, &lines);

    Ok(match format {
        DocFormat::Markdown => render_markdown(module, &items),
        DocFormat::Html => render_html(module, &items),
    })
}

// ---------------------------------------------------------------------------
// Documentation extraction
// ---------------------------------------------------------------------------

/// A single documented declaration.
struct DocItem {
    section: Section,
    name: String,
    visibility: Visibility,
    docs: Vec<String>,
    signature: String,
    /// Methods of an `impl` block (empty for every other item kind).
    methods: Vec<DocMethod>,
}

/// A method inside an `impl` block.
struct DocMethod {
    name: String,
    visibility: Visibility,
    docs: Vec<String>,
    signature: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Structs,
    Enums,
    Traits,
    Implementations,
    Functions,
    Constants,
    TypeAliases,
    Tests,
    Imports,
}

impl Section {
    /// Sections are always rendered in this fixed order.
    const ORDER: [Section; 9] = [
        Section::Structs,
        Section::Enums,
        Section::Traits,
        Section::Implementations,
        Section::Functions,
        Section::Constants,
        Section::TypeAliases,
        Section::Tests,
        Section::Imports,
    ];

    fn title(self) -> &'static str {
        match self {
            Section::Structs => "Structs",
            Section::Enums => "Enums",
            Section::Traits => "Traits",
            Section::Implementations => "Implementations",
            Section::Functions => "Functions",
            Section::Constants => "Constants",
            Section::TypeAliases => "Type aliases",
            Section::Tests => "Tests",
            Section::Imports => "Imports",
        }
    }
}

impl DocItem {
    fn heading(&self) -> String {
        match self.section {
            Section::Implementations => format!("impl {}", self.name),
            _ => self.name.clone(),
        }
    }
}

fn collect_items(decls: &[Decl], lines: &[&str]) -> Vec<DocItem> {
    let mut items = Vec::new();

    for decl in decls {
        let docs = docs_above(lines, decl.span().start.line);
        match decl {
            Decl::Import(d) => {
                let (name, signature) = match &d.source {
                    ImportSource::Module(path) => {
                        let path = render_path(path);
                        (path.clone(), format!("import {path}"))
                    }
                    ImportSource::File(file) => (
                        file.alias.name.clone(),
                        format!("import \"{}\" as {}", file.path, file.alias.name),
                    ),
                };
                items.push(DocItem {
                    section: Section::Imports,
                    name,
                    visibility: d.visibility,
                    docs,
                    signature,
                    methods: Vec::new(),
                });
            }
            Decl::Const(d) => items.push(DocItem {
                section: Section::Constants,
                name: d.name.name.clone(),
                visibility: d.visibility,
                docs,
                signature: format!("const {}: {}", d.name.name, render_type(&d.ty)),
                methods: Vec::new(),
            }),
            Decl::TypeAlias(d) => items.push(DocItem {
                section: Section::TypeAliases,
                name: d.name.name.clone(),
                visibility: d.visibility,
                docs,
                signature: format!("type {} = {}", d.name.name, render_type(&d.ty)),
                methods: Vec::new(),
            }),
            Decl::Struct(d) => items.push(DocItem {
                section: Section::Structs,
                name: d.name.name.clone(),
                visibility: d.visibility,
                docs,
                signature: render_struct(d),
                methods: Vec::new(),
            }),
            Decl::Enum(d) => items.push(DocItem {
                section: Section::Enums,
                name: d.name.name.clone(),
                visibility: d.visibility,
                docs,
                signature: render_enum(d),
                methods: Vec::new(),
            }),
            Decl::Trait(d) => items.push(DocItem {
                section: Section::Traits,
                name: d.name.name.clone(),
                visibility: d.visibility,
                docs,
                signature: render_trait(d),
                methods: Vec::new(),
            }),
            Decl::Impl(d) => {
                let methods = d
                    .methods
                    .iter()
                    .map(|method| DocMethod {
                        name: method.name.name.clone(),
                        visibility: method.visibility,
                        docs: docs_above(lines, method.span.start.line),
                        signature: render_fn_decl(method),
                    })
                    .collect();
                items.push(DocItem {
                    section: Section::Implementations,
                    name: render_type(&d.self_ty),
                    visibility: d.visibility,
                    docs,
                    signature: render_impl(d),
                    methods,
                });
            }
            Decl::Fn(d) => items.push(DocItem {
                section: Section::Functions,
                name: d.name.name.clone(),
                visibility: d.visibility,
                docs,
                signature: render_fn_decl(d),
                methods: Vec::new(),
            }),
            Decl::Test(d) => items.push(DocItem {
                section: Section::Tests,
                name: format!("\"{}\"", escape_test_description(&d.description)),
                visibility: d.visibility,
                docs,
                signature: format!("test \"{}\"", escape_test_description(&d.description)),
                methods: Vec::new(),
            }),
        }
    }

    items
}

/// Returns the `///` documentation block directly above a 1-based line.
///
/// A blank or non-documentation line ends the block, so a blank line between a
/// comment and a declaration detaches the comment.
fn docs_above(lines: &[&str], start_line: u32) -> Vec<String> {
    if start_line <= 1 {
        return Vec::new();
    }

    let mut index = start_line as usize - 2;
    let mut collected = Vec::new();
    while let Some(line) = lines.get(index) {
        let Some(text) = doc_line_text(line) else {
            break;
        };
        collected.push(text);
        if index == 0 {
            break;
        }
        index -= 1;
    }
    collected.reverse();
    collected
}

/// Strips a `///` prefix and one optional following space.
///
/// `//!` and `////` are not documentation comments for declarations.
fn doc_line_text(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    let rest = trimmed.strip_prefix("///")?;
    if rest.starts_with('/') {
        return None;
    }
    Some(rest.strip_prefix(' ').unwrap_or(rest).to_string())
}

// ---------------------------------------------------------------------------
// Signature rendering
// ---------------------------------------------------------------------------

fn render_struct(decl: &StructDecl) -> String {
    let fields: Vec<String> = decl
        .fields
        .iter()
        .map(|field| format!("{}: {}", field.name.name, render_type(&field.ty)))
        .collect();
    format!(
        "struct {}{} {}",
        decl.name.name,
        render_generics(&decl.generics),
        brace_comma(&fields)
    )
}

fn render_enum(decl: &EnumDecl) -> String {
    let variants: Vec<String> = decl
        .variants
        .iter()
        .map(|variant| {
            if variant.payload.is_empty() {
                variant.name.name.clone()
            } else {
                let payload: Vec<String> = variant.payload.iter().map(render_type).collect();
                format!("{}({})", variant.name.name, payload.join(", "))
            }
        })
        .collect();
    format!(
        "enum {}{} {}",
        decl.name.name,
        render_generics(&decl.generics),
        brace_comma(&variants)
    )
}

fn render_trait(decl: &TraitDecl) -> String {
    let methods: Vec<String> = decl.methods.iter().map(|method| render_fn_sig(&method.sig)).collect();
    format!(
        "trait {}{} {}",
        decl.name.name,
        render_generics(&decl.generics),
        brace_semi(&methods)
    )
}

fn render_impl(decl: &ImplDecl) -> String {
    let header = match &decl.trait_ty {
        Some(trait_ty) => format!(
            "impl {} for {}",
            render_type(trait_ty),
            render_type(&decl.self_ty)
        ),
        None => format!("impl {}", render_type(&decl.self_ty)),
    };
    let methods: Vec<String> = decl.methods.iter().map(render_fn_decl).collect();
    format!("{} {}", header, brace_semi(&methods))
}

fn render_fn_decl(decl: &FnDecl) -> String {
    format!(
        "fn {}{}({}) -> {}{}",
        decl.name.name,
        render_generics(&decl.generics),
        render_params(&decl.params),
        render_type(&decl.ret),
        render_where(&decl.where_clause)
    )
}

fn render_fn_sig(sig: &FnSig) -> String {
    format!(
        "fn {}({}) -> {}",
        sig.name.name,
        render_params(&sig.params),
        render_type(&sig.ret)
    )
}

fn render_params(params: &[Param]) -> String {
    params
        .iter()
        .map(|param| match &param.ty {
            Some(ty) => format!("{}: {}", param.name.name, render_type(ty)),
            // A bare `self` receiver has no explicit type.
            None => param.name.name.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn render_generics(generics: &Option<Generics>) -> String {
    let Some(generics) = generics else {
        return String::new();
    };
    if generics.params.is_empty() {
        return String::new();
    }
    let params: Vec<String> = generics
        .params
        .iter()
        .map(|param| {
            if param.bounds.is_empty() {
                param.name.name.clone()
            } else {
                format!("{}: {}", param.name.name, render_bounds(&param.bounds))
            }
        })
        .collect();
    format!("<{}>", params.join(", "))
}

fn render_where(where_clause: &Option<WhereClause>) -> String {
    let Some(where_clause) = where_clause else {
        return String::new();
    };
    if where_clause.predicates.is_empty() {
        return String::new();
    }
    let predicates: Vec<String> = where_clause
        .predicates
        .iter()
        .map(|predicate| {
            format!(
                "{}: {}",
                predicate.name.name,
                render_bounds(&predicate.bounds)
            )
        })
        .collect();
    format!(" where {}", predicates.join(", "))
}

fn render_bounds(bounds: &[Path]) -> String {
    bounds
        .iter()
        .map(render_path)
        .collect::<Vec<_>>()
        .join(" + ")
}

fn render_path(path: &Path) -> String {
    path.segments
        .iter()
        .map(|segment| segment.name.as_str())
        .collect::<Vec<_>>()
        .join("::")
}

fn render_type(ty: &TypeExpr) -> String {
    match &ty.kind {
        TypeExprKind::Path { path, args } => {
            let name = render_path(path);
            if args.is_empty() {
                name
            } else {
                let args: Vec<String> = args.iter().map(render_type).collect();
                format!("{}<{}>", name, args.join(", "))
            }
        }
        TypeExprKind::Array { elem, len } => match len {
            Some(len) => format!("[{}; {}]", render_type(elem), render_expr(len)),
            None => format!("[{}]", render_type(elem)),
        },
        TypeExprKind::Ref { mutable, ty } => {
            if *mutable {
                format!("&var {}", render_type(ty))
            } else {
                format!("&{}", render_type(ty))
            }
        }
        TypeExprKind::Fn { params, ret } => {
            let params: Vec<String> = params.iter().map(render_type).collect();
            format!("fn({}) -> {}", params.join(", "), render_type(ret))
        }
        TypeExprKind::Unit => "Unit".to_string(),
        TypeExprKind::Option(inner) => format!("{}?", render_type(inner)),
        TypeExprKind::Error => "<error>".to_string(),
    }
}

/// Minimal expression rendering used for array lengths (`[T; 3]`).
fn render_expr(expr: &ast::Expr) -> String {
    use ast::ExprKind;
    match &expr.kind {
        ExprKind::Int(text) | ExprKind::Float(text) => text.clone(),
        ExprKind::Bool(value) => value.to_string(),
        ExprKind::Path(path) => render_path(path),
        ExprKind::Paren(inner) => format!("({})", render_expr(inner)),
        ExprKind::Unary { op, operand } => {
            let op = match op {
                ast::UnaryOp::Neg => "-",
                ast::UnaryOp::Pos => "+",
                ast::UnaryOp::Not => "!",
                ast::UnaryOp::BitNot => "~",
                ast::UnaryOp::Ref { .. } => "&",
            };
            format!("{}{}", op, render_expr(operand))
        }
        ExprKind::Binary { left, op, right } => {
            format!(
                "{} {} {}",
                render_expr(left),
                render_binary_op(*op),
                render_expr(right)
            )
        }
        _ => "_".to_string(),
    }
}

fn render_binary_op(op: ast::BinaryOp) -> &'static str {
    use ast::BinaryOp;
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

fn brace_comma(items: &[String]) -> String {
    if items.is_empty() {
        "{}".to_string()
    } else {
        format!("{{ {} }}", items.join(", "))
    }
}

fn brace_semi(items: &[String]) -> String {
    if items.is_empty() {
        "{}".to_string()
    } else {
        format!("{{ {} }}", items.join("; "))
    }
}

fn visibility_marker(visibility: Visibility) -> &'static str {
    match visibility {
        Visibility::Public => "pub",
        Visibility::Private => "(private)",
    }
}

fn escape_test_description(description: &str) -> String {
    description.replace('\\', "\\\\").replace('"', "\\\"")
}

// ---------------------------------------------------------------------------
// Markdown rendering
// ---------------------------------------------------------------------------

fn render_markdown(module: &str, items: &[DocItem]) -> String {
    let mut out = String::new();
    out.push_str(&format!("# {}\n\n", module));
    out.push_str("Generated by tess doc.\n");

    for section in Section::ORDER {
        let group: Vec<&DocItem> = items
            .iter()
            .filter(|item| item.section == section)
            .collect();
        if group.is_empty() {
            continue;
        }

        out.push_str(&format!("\n## {}\n", section.title()));
        for item in group {
            out.push_str(&format!("\n### {}\n", item.heading()));
            out.push_str(&format!("{}\n", visibility_marker(item.visibility)));
            push_markdown_docs(&mut out, &item.docs);
            push_markdown_code(&mut out, &item.signature);

            for method in &item.methods {
                out.push_str(&format!("\n#### {}\n", method.name));
                out.push_str(&format!("{}\n", visibility_marker(method.visibility)));
                push_markdown_docs(&mut out, &method.docs);
                push_markdown_code(&mut out, &method.signature);
            }
        }
    }

    trim_trailing_newlines(&mut out);
    out.push('\n');
    out
}

fn push_markdown_docs(out: &mut String, docs: &[String]) {
    if docs.is_empty() {
        return;
    }
    out.push('\n');
    for line in docs {
        out.push_str(line);
        out.push('\n');
    }
}

fn push_markdown_code(out: &mut String, signature: &str) {
    out.push_str("\n```tess\n");
    out.push_str(signature);
    out.push('\n');
    out.push_str("```\n");
}

fn trim_trailing_newlines(out: &mut String) {
    while out.ends_with('\n') {
        out.pop();
    }
}

// ---------------------------------------------------------------------------
// HTML rendering
// ---------------------------------------------------------------------------

fn render_html(module: &str, items: &[DocItem]) -> String {
    let module = escape_html(module);
    let mut out = String::new();
    out.push_str("<!DOCTYPE html>\n<html>\n<head>\n");
    out.push_str("<meta charset=\"utf-8\">\n");
    out.push_str(&format!("<title>{}</title>\n", module));
    out.push_str("</head>\n<body>\n");
    out.push_str(&format!("<h1>{}</h1>\n", module));
    out.push_str("<p>Generated by tess doc.</p>\n");

    for section in Section::ORDER {
        let group: Vec<&DocItem> = items
            .iter()
            .filter(|item| item.section == section)
            .collect();
        if group.is_empty() {
            continue;
        }

        out.push_str(&format!("<h2>{}</h2>\n", section.title()));
        for item in group {
            out.push_str(&format!("<h3>{}</h3>\n", escape_html(&item.heading())));
            out.push_str(&format!("<p>{}</p>\n", visibility_marker(item.visibility)));
            push_html_docs(&mut out, &item.docs);
            push_html_code(&mut out, &item.signature);

            for method in &item.methods {
                out.push_str(&format!("<h4>{}</h4>\n", escape_html(&method.name)));
                out.push_str(&format!(
                    "<p>{}</p>\n",
                    visibility_marker(method.visibility)
                ));
                push_html_docs(&mut out, &method.docs);
                push_html_code(&mut out, &method.signature);
            }
        }
    }

    out.push_str("</body>\n</html>\n");
    out
}

fn push_html_docs(out: &mut String, docs: &[String]) {
    if docs.is_empty() {
        return;
    }
    out.push_str("<p>");
    out.push_str(&escape_html(&docs.join("\n")));
    out.push_str("</p>\n");
}

fn push_html_code(out: &mut String, signature: &str) {
    out.push_str("<pre><code class=\"language-tess\">");
    out.push_str(&escape_html(signature));
    out.push_str("</code></pre>\n");
}

/// Escapes text for HTML/XML: `& < > "`.
fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doc_comment_attaches_and_blank_line_breaks_it() {
        let source = r#"
/// A point in space.
pub struct Point {
    pub x: Int,
    pub y: Int,
}

/// Detached comment.

fn lonely() -> Unit {
    return;
}
"#;
        let markdown = generate(source, "geometry", DocFormat::Markdown).unwrap();
        assert!(markdown.contains("A point in space."));
        assert!(!markdown.contains("Detached comment."));
    }

    #[test]
    fn markdown_contains_doc_text_and_signatures() {
        let source = r#"
/// A point.
pub struct Point {
    pub x: Int,
    pub y: Int,
}

/// Moves a point.
fn shift(p: &var Point, dx: Int) -> Unit {
    return;
}

pub const LIMIT: Int = 3;

test "adds" {
    assert(true, "ok");
}
"#;
        let markdown = generate(source, "geometry", DocFormat::Markdown).unwrap();

        assert!(markdown.starts_with("# geometry\n\nGenerated by tess doc.\n"));
        assert!(markdown.contains("## Structs"));
        assert!(markdown.contains("### Point"));
        assert!(markdown.contains("A point."));
        assert!(markdown.contains("struct Point { x: Int, y: Int }"));
        assert!(markdown.contains("## Functions"));
        assert!(markdown.contains("fn shift(p: &var Point, dx: Int) -> Unit"));
        assert!(markdown.contains("## Constants"));
        assert!(markdown.contains("const LIMIT: Int"));
        assert!(markdown.contains("## Tests"));
        assert!(markdown.contains("test \"adds\""));
        assert!(markdown.ends_with('\n'));
        assert!(!markdown.ends_with("\n\n"));
        assert_eq!(markdown.replace("\r\n", "\n"), markdown);
    }

    #[test]
    fn html_escapes_doc_text_and_signatures() {
        let source = r#"
/// Returns `a < b && c > d` values.
fn compare(a: Int, b: Int) -> Bool {
    return a < b;
}
"#;
        let html = generate(source, "cmp", DocFormat::Html).unwrap();

        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("<meta charset=\"utf-8\">"));
        assert!(html.contains("<h1>cmp</h1>"));
        assert!(html.contains("&lt;"));
        assert!(html.contains("&amp;&amp;"));
        assert!(html.contains("&gt;"));
        assert!(!html.contains("a < b"));
        assert!(html.contains("<pre><code class=\"language-tess\">"));
        assert!(html.contains("fn compare(a: Int, b: Int) -&gt; Bool"));
        assert!(html.ends_with("</html>\n"));
    }

    #[test]
    fn sections_and_items_are_deterministic() {
        let source = r#"
import std::fs;

/// Second function.
fn second() -> Unit {
    return;
}

/// First function.
fn first() -> Unit {
    return;
}

/// A constant.
pub const N: Int = 1;

/// Alias.
type Text = String;

/// A struct.
struct S {
    x: Int,
}

/// An enum.
enum E {
    A,
    B(Int),
}
"#;
        let first = generate(source, "m", DocFormat::Markdown).unwrap();
        let second = generate(source, "m", DocFormat::Markdown).unwrap();
        assert_eq!(first, second);

        let structs = first.find("## Structs").unwrap();
        let enums = first.find("## Enums").unwrap();
        let functions = first.find("## Functions").unwrap();
        let constants = first.find("## Constants").unwrap();
        let aliases = first.find("## Type aliases").unwrap();
        let imports = first.find("## Imports").unwrap();
        assert!(structs < enums);
        assert!(enums < functions);
        assert!(functions < constants);
        assert!(constants < aliases);
        assert!(aliases < imports);

        // Items keep source order within a section (second is declared first).
        let second_fn = first.find("### second").unwrap();
        let first_fn = first.find("### first").unwrap();
        assert!(second_fn < first_fn);
    }

    #[test]
    fn implementations_are_their_own_section_with_method_docs() {
        let source = r#"
/// A point.
pub struct Point {
    pub x: Int,
}

impl Point {
    /// Creates the origin.
    pub fn origin() -> Point {
        return Point { x: 0 };
    }
}

/// A shape.
pub trait Shape {
    fn area(self: &Self) -> Int;
}

impl Shape for Point {
    fn area(self: &Self) -> Int {
        return self.x;
    }
}
"#;
        let markdown = generate(source, "geometry", DocFormat::Markdown).unwrap();

        let traits = markdown.find("## Traits").unwrap();
        let implementations = markdown.find("## Implementations").unwrap();
        assert!(traits < implementations);

        assert!(markdown.contains("trait Shape { fn area(self: &Self) -> Int }"));
        assert!(markdown.contains("### impl Point"));
        assert!(markdown.contains("impl Shape for Point"));
        assert!(markdown.contains("#### origin"));
        assert!(markdown.contains("Creates the origin."));
    }

    #[test]
    fn syntax_errors_are_returned_sorted() {
        let result = generate("fn broken( {", "bad", DocFormat::Markdown);
        let diagnostics = result.expect_err("syntax errors must fail");

        assert!(!diagnostics.is_empty());
        assert!(diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == Severity::Error));

        let mut sorted = diagnostics.clone();
        crate::sort_diagnostics(&mut sorted);
        assert_eq!(diagnostics, sorted);
    }
}
