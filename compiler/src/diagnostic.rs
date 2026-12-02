//! Structured diagnostics (human readable and JSON Lines), following §7 of the
//! language specification.

use crate::json;
use crate::span::Span;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
    Lint,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Lint => "lint",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub kind: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fix {
    pub kind: String,
    pub span: Span,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// Stable error code, e.g. `E2001`. See §7.1 of the spec.
    pub code: &'static str,
    pub severity: Severity,
    pub message: String,
    pub span: Span,
    pub notes: Vec<Note>,
    pub fixes: Vec<Fix>,
}

impl Diagnostic {
    pub fn error(code: &'static str, message: impl Into<String>, span: Span) -> Self {
        Self {
            code,
            severity: Severity::Error,
            message: message.into(),
            span,
            notes: Vec::new(),
            fixes: Vec::new(),
        }
    }

    pub fn note(mut self, kind: impl Into<String>, text: impl Into<String>) -> Self {
        self.notes.push(Note {
            kind: kind.into(),
            text: text.into(),
        });
        self
    }

    pub fn with_fix(
        mut self,
        kind: impl Into<String>,
        span: Span,
        text: impl Into<String>,
    ) -> Self {
        self.fixes.push(Fix {
            kind: kind.into(),
            span,
            text: text.into(),
        });
        self
    }

    /// Renders the diagnostic for a terminal, including a source excerpt.
    pub fn render_human(&self, file: &str, source: &str) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "{}[{}]: {}\n",
            self.severity.as_str(),
            self.code,
            self.message
        ));
        out.push_str(&format!(
            "  --> {}:{}:{}\n",
            file, self.span.start.line, self.span.start.column
        ));

        if let Some(line_text) = source
            .lines()
            .nth(self.span.start.line.saturating_sub(1) as usize)
        {
            let gutter = self.span.start.line.to_string();
            let padding = " ".repeat(gutter.len());
            out.push_str(&format!("{} |\n", padding));
            out.push_str(&format!("{} | {}\n", gutter, line_text));

            let caret_col = self.span.start.column.saturating_sub(1) as usize;
            let width = if self.span.end.line == self.span.start.line {
                self.span
                    .end
                    .column
                    .saturating_sub(self.span.start.column)
                    .max(1) as usize
            } else {
                1
            };
            out.push_str(&format!(
                "{} | {}{}\n",
                padding,
                " ".repeat(caret_col),
                "^".repeat(width)
            ));
        }

        for note in &self.notes {
            if note.kind.is_empty() {
                out.push_str(&format!("note: {}\n", note.text));
            } else {
                out.push_str(&format!("note[{}]: {}\n", note.kind, note.text));
            }
        }
        out
    }

    /// Renders the diagnostic as a single JSON object (JSON Lines format, §7.3).
    pub fn to_json(&self, file: &str) -> String {
        let notes = self
            .notes
            .iter()
            .map(|n| {
                format!(
                    "{{\"kind\":{},\"text\":{}}}",
                    json::quoted(&n.kind),
                    json::quoted(&n.text)
                )
            })
            .collect::<Vec<_>>()
            .join(",");

        let fixes = self
            .fixes
            .iter()
            .map(|f| {
                format!(
                    "{{\"kind\":{},\"span\":{},\"text\":{}}}",
                    json::quoted(&f.kind),
                    span_json(&f.span),
                    json::quoted(&f.text)
                )
            })
            .collect::<Vec<_>>()
            .join(",");

        format!(
            "{{\"code\":{},\"severity\":{},\"message\":{},\"span\":{},\"notes\":[{}],\"fixes\":[{}]}}",
            json::quoted(self.code),
            json::quoted(self.severity.as_str()),
            json::quoted(&self.message),
            span_json_with_file(&self.span, file),
            notes,
            fixes
        )
    }
}

fn span_json(span: &Span) -> String {
    format!(
        "{{\"start\":{{\"line\":{},\"column\":{}}},\"end\":{{\"line\":{},\"column\":{}}}}}",
        span.start.line, span.start.column, span.end.line, span.end.column
    )
}

fn span_json_with_file(span: &Span, file: &str) -> String {
    format!(
        "{{\"file\":{},\"start\":{{\"line\":{},\"column\":{}}},\"end\":{{\"line\":{},\"column\":{}}}}}",
        json::quoted(file),
        span.start.line,
        span.start.column,
        span.end.line,
        span.end.column
    )
}
