//! M10: dynamic-library contract (`tess.toml`) and ABI artifact generation.
//!
//! The manifest is the single source of truth for exported functions. This
//! module parses the strict TOML subset described in §4.1 of the v0.3 plan,
//! validates exported signatures against the restricted FFI subset (§5.1),
//! and generates the deterministic artifacts consumed by external callers:
//!
//! - `tess_abi.h` — shared C preamble;
//! - `<name>.h` — per-library declarations;
//! - `<name>.tessabi.json` — machine-readable contract;
//! - `exports.c` / `abi_info.c` — M11 wrappers and per-library ABI constants.
//!
//! All generation is deterministic: no timestamps, fixed key order, LF, two
//! spaces and exports sorted by Tess name.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use crate::ast::*;
use crate::diagnostic::Diagnostic;
use crate::json;
use crate::obj::elf::DynamicImage;
use crate::obj::pe::PeImage;
use crate::span::{Pos, Span};
use crate::ty::{FloatTy, IntTy, Ty};

pub const SCHEMA: &str = "tess-abi/1";
pub const RUNTIME_LAYOUT: &str = "tess-rt/1";

// ---------------------------------------------------------------------------
// Diagnostics carrying their originating file
// ---------------------------------------------------------------------------

/// A diagnostic plus the file/source it points into. Manifest errors point at
/// `tess.toml`; signature errors point at the Tess source.
#[derive(Debug, Clone)]
pub struct AbiDiagnostic {
    pub diagnostic: Diagnostic,
    pub file: String,
    pub source: String,
}

impl AbiDiagnostic {
    pub(crate) fn source(diagnostic: Diagnostic, file: &str, source: &str) -> Self {
        Self {
            diagnostic,
            file: file.to_string(),
            source: source.to_string(),
        }
    }
}

// ---------------------------------------------------------------------------
// Strict TOML subset
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum TomlValue {
    String(String),
    Integer(i64),
    Bool(bool),
    Array(Vec<TomlValue>),
    InlineTable(Vec<(String, TomlValue)>),
}

#[derive(Debug, Clone)]
pub struct TomlEntry {
    pub key: String,
    pub value: TomlValue,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct TomlTable {
    pub name: String,
    pub entries: Vec<TomlEntry>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct TomlDoc {
    pub tables: Vec<TomlTable>,
    pub span: Span,
}

struct TomlParser<'a> {
    source: &'a str,
    chars: Vec<char>,
    file: &'a str,
    diagnostics: Vec<AbiDiagnostic>,
}

impl<'a> TomlParser<'a> {
    fn new(source: &'a str, file: &'a str) -> Self {
        Self {
            source,
            chars: source.chars().collect(),
            file,
            diagnostics: Vec::new(),
        }
    }

    fn span_at(&self, offset: usize, len: usize) -> Span {
        let (line, column) = position_of(self.source, offset);
        Span::new(
            Pos::new(offset, line, column),
            Pos::new(offset + len, line, column + len as u32),
        )
    }

    fn error(&mut self, message: impl Into<String>, span: Span) {
        self.diagnostics.push(AbiDiagnostic::source(
            Diagnostic::error("E9004", message, span),
            self.file,
            self.source,
        ));
    }

    fn parse(mut self) -> (TomlDoc, Vec<AbiDiagnostic>) {
        let mut tables: Vec<TomlTable> = vec![TomlTable {
            name: String::new(),
            entries: Vec::new(),
            span: self.span_at(0, 0),
        }];
        let mut index = 0usize;
        let total = self.chars.len();

        while index < total {
            // Skip whitespace and blank lines.
            while index < total && matches!(self.chars[index], ' ' | '\t' | '\r' | '\n') {
                index += 1;
            }
            if index >= total {
                break;
            }
            if self.chars[index] == '#' {
                while index < total && self.chars[index] != '\n' {
                    index += 1;
                }
                continue;
            }

            if self.chars[index] == '[' {
                let start = index;
                if index + 1 < total && self.chars[index + 1] == '[' {
                    self.error(
                        "array-of-tables (`[[...]]`) is not supported",
                        self.span_at(start, 2),
                    );
                    while index < total && self.chars[index] != '\n' {
                        index += 1;
                    }
                    continue;
                }
                index += 1;
                let name_start = index;
                while index < total && self.chars[index] != ']' && self.chars[index] != '\n' {
                    index += 1;
                }
                if index >= total || self.chars[index] != ']' {
                    self.error("unterminated table header", self.span_at(start, 1));
                    continue;
                }
                let name: String = self.chars[name_start..index].iter().collect();
                let name = name.trim().to_string();
                index += 1;
                if !valid_table_name(&name) {
                    self.error(
                        format!("invalid table name `{name}`"),
                        self.span_at(name_start, name.len()),
                    );
                    continue;
                }
                if tables.iter().any(|table| table.name == name) {
                    self.error(
                        format!("duplicate table `[{name}]`"),
                        self.span_at(start, name.len() + 2),
                    );
                    continue;
                }
                let table_span = self.span_at(start, name.len() + 2);
                tables.push(TomlTable {
                    name,
                    entries: Vec::new(),
                    span: table_span,
                });
                continue;
            }

            let key_start = index;
            while index < total
                && self.chars[index] != '='
                && self.chars[index] != '\n'
                && self.chars[index] != '#'
            {
                index += 1;
            }
            let key: String = self.chars[key_start..index].iter().collect();
            let key = key.trim().to_string();
            if index >= total || self.chars[index] != '=' {
                self.error(
                    "expected `key = value`",
                    self.span_at(key_start, key.len().max(1)),
                );
                while index < total && self.chars[index] != '\n' {
                    index += 1;
                }
                continue;
            }
            index += 1;
            if !valid_key(&key) {
                self.error(
                    format!("invalid key `{key}`"),
                    self.span_at(key_start, key.len()),
                );
                while index < total && self.chars[index] != '\n' {
                    index += 1;
                }
                continue;
            }

            let value_start = index;
            match self.parse_value(&mut index) {
                Some(value) => {
                    let end = index;
                    // Only whitespace/comments may follow on the line.
                    while index < total && matches!(self.chars[index], ' ' | '\t' | '\r') {
                        index += 1;
                    }
                    if index < total && self.chars[index] == '#' {
                        while index < total && self.chars[index] != '\n' {
                            index += 1;
                        }
                    }
                    if index < total && self.chars[index] != '\n' {
                        self.error("expected end of line after value", self.span_at(index, 1));
                        while index < total && self.chars[index] != '\n' {
                            index += 1;
                        }
                    }
                    let table = tables.last_mut().expect("current table");
                    if table.entries.iter().any(|entry| entry.key == key) {
                        self.error(
                            format!("duplicate key `{key}` in `[{}]`", table.name),
                            self.span_at(key_start, key.len()),
                        );
                    } else {
                        table.entries.push(TomlEntry {
                            key,
                            value,
                            span: self.span_at(value_start, end.saturating_sub(value_start)),
                        });
                    }
                }
                None => {
                    while index < total && self.chars[index] != '\n' {
                        index += 1;
                    }
                }
            }
        }

        let span = self.span_at(0, self.chars.len());
        (TomlDoc { tables, span }, self.diagnostics)
    }

    fn skip_spaces(&self, index: &mut usize) {
        while *index < self.chars.len() && matches!(self.chars[*index], ' ' | '\t' | '\r' | '\n') {
            *index += 1;
        }
    }

    fn parse_value(&mut self, index: &mut usize) -> Option<TomlValue> {
        self.skip_spaces(index);
        let start = *index;
        if start >= self.chars.len() {
            self.error("missing value", self.span_at(start, 0));
            return None;
        }
        match self.chars[start] {
            '"' => {
                if start + 2 < self.chars.len()
                    && self.chars[start + 1] == '"'
                    && self.chars[start + 2] == '"'
                {
                    self.error(
                        "multi-line strings are not supported",
                        self.span_at(start, 3),
                    );
                    return None;
                }
                self.parse_string(index)
            }
            '[' => self.parse_array(index),
            '{' => self.parse_inline_table(index),
            '-' | '0'..='9' => {
                let mut end = *index;
                while end < self.chars.len()
                    && (self.chars[end].is_ascii_digit()
                        || self.chars[end] == '-'
                        || self.chars[end] == '+'
                        || self.chars[end] == '_')
                {
                    end += 1;
                }
                if end < self.chars.len() && matches!(self.chars[end], '.' | 'e' | 'E') {
                    self.error("floats and dates are not supported", self.span_at(start, 1));
                    *index = end;
                    return None;
                }
                let text: String = self.chars[*index..end]
                    .iter()
                    .filter(|ch| **ch != '_')
                    .collect();
                *index = end;
                match text.parse::<i64>() {
                    Ok(value) => Some(TomlValue::Integer(value)),
                    Err(_) => {
                        self.error("invalid integer", self.span_at(start, end - start));
                        None
                    }
                }
            }
            _ => {
                let mut end = *index;
                while end < self.chars.len()
                    && (self.chars[end].is_ascii_alphanumeric() || self.chars[end] == '_')
                {
                    end += 1;
                }
                let word: String = self.chars[*index..end].iter().collect();
                *index = end;
                match word.as_str() {
                    "true" => Some(TomlValue::Bool(true)),
                    "false" => Some(TomlValue::Bool(false)),
                    "" => {
                        self.error("invalid value", self.span_at(start, 1));
                        None
                    }
                    _ => {
                        self.error(
                            format!("unsupported value `{word}` (only strings, integers, booleans, arrays and inline tables)"),
                            self.span_at(start, word.len()),
                        );
                        None
                    }
                }
            }
        }
    }

    fn parse_string(&mut self, index: &mut usize) -> Option<TomlValue> {
        let start = *index;
        *index += 1;
        let mut out = String::new();
        while *index < self.chars.len() {
            let ch = self.chars[*index];
            match ch {
                '"' => {
                    *index += 1;
                    return Some(TomlValue::String(out));
                }
                '\n' => {
                    self.error("unterminated string", self.span_at(start, 1));
                    return None;
                }
                '\\' => {
                    *index += 1;
                    let escape = *self.chars.get(*index)?;
                    *index += 1;
                    match escape {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        other => {
                            self.error(
                                format!("unsupported escape `\\{other}`"),
                                self.span_at(*index - 1, 1),
                            );
                        }
                    }
                }
                other => {
                    out.push(other);
                    *index += 1;
                }
            }
        }
        self.error("unterminated string", self.span_at(start, 1));
        None
    }

    fn parse_array(&mut self, index: &mut usize) -> Option<TomlValue> {
        let start = *index;
        *index += 1;
        let mut values = Vec::new();
        loop {
            self.skip_spaces(index);
            if *index >= self.chars.len() {
                self.error("unterminated array", self.span_at(start, 1));
                return None;
            }
            if self.chars[*index] == ']' {
                *index += 1;
                return Some(TomlValue::Array(values));
            }
            match self.parse_value(index) {
                Some(value) => values.push(value),
                None => return None,
            }
            self.skip_spaces(index);
            if *index < self.chars.len() && self.chars[*index] == ',' {
                *index += 1;
                continue;
            }
            if *index < self.chars.len() && self.chars[*index] == ']' {
                *index += 1;
                return Some(TomlValue::Array(values));
            }
            self.error("expected `,` or `]` in array", self.span_at(*index, 1));
            return None;
        }
    }

    fn parse_inline_table(&mut self, index: &mut usize) -> Option<TomlValue> {
        let start = *index;
        *index += 1;
        let mut entries: Vec<(String, TomlValue)> = Vec::new();
        loop {
            self.skip_spaces(index);
            if *index >= self.chars.len() {
                self.error("unterminated inline table", self.span_at(start, 1));
                return None;
            }
            if self.chars[*index] == '}' {
                *index += 1;
                return Some(TomlValue::InlineTable(entries));
            }
            let key_start = *index;
            while *index < self.chars.len()
                && self.chars[*index] != '='
                && self.chars[*index] != '}'
                && self.chars[*index] != ','
            {
                *index += 1;
            }
            let key: String = self.chars[key_start..*index].iter().collect();
            let key = key.trim().to_string();
            if *index >= self.chars.len() || self.chars[*index] != '=' {
                self.error(
                    "expected `key = value` in inline table",
                    self.span_at(key_start, 1),
                );
                return None;
            }
            *index += 1;
            if !valid_key(&key) {
                self.error(
                    format!("invalid inline-table key `{key}`"),
                    self.span_at(key_start, key.len()),
                );
                return None;
            }
            let value = self.parse_value(index)?;
            if entries.iter().any(|(existing, _)| *existing == key) {
                self.error(
                    format!("duplicate inline-table key `{key}`"),
                    self.span_at(key_start, key.len()),
                );
                return None;
            }
            entries.push((key, value));
            self.skip_spaces(index);
            if *index < self.chars.len() && self.chars[*index] == ',' {
                *index += 1;
                continue;
            }
            if *index < self.chars.len() && self.chars[*index] == '}' {
                *index += 1;
                return Some(TomlValue::InlineTable(entries));
            }
            self.error(
                "expected `,` or `}` in inline table",
                self.span_at(*index, 1),
            );
            return None;
        }
    }
}

fn position_of(source: &str, offset: usize) -> (u32, u32) {
    let mut line = 1u32;
    let mut column = 1u32;
    for (index, ch) in source.chars().enumerate() {
        if index >= offset {
            break;
        }
        if ch == '\n' {
            line += 1;
            column = 1;
        } else {
            column += 1;
        }
    }
    (line, column)
}

fn valid_table_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .split('.')
            .all(|segment| !segment.is_empty() && valid_key(segment))
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

fn valid_package_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_lowercase() => {}
        _ => return false,
    }
    chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
}

fn valid_symbol(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return false,
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

// ---------------------------------------------------------------------------
// Manifest model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ExportEntry {
    pub name: String,
    pub symbol: Option<String>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct LibSection {
    pub kind: String,
    pub root: Option<String>,
    pub abi: Option<String>,
    pub abi_version: Option<i64>,
    pub exports: Vec<ExportEntry>,
}

#[derive(Debug, Clone)]
pub struct PluginSection {
    pub alias: String,
    pub abi: Option<String>,
    /// Static source root (`source`), also usable by dynamic auto-build.
    pub source: Option<String>,
    /// Prebuilt Tess Library archive (`tlb`, v0.6.6).
    pub tlb: Option<String>,
    /// Reserved optional file digest for dynamic loading (R1105).
    pub sha256: Option<String>,
    pub mode: Option<String>,
    /// Per-plugin output directory for the generated `.dll`/`.so` (v0.6.10).
    pub output: Option<String>,
    /// Compile-time export mode of a dependent plugin (`static`/`dynamic`,
    /// v0.6.11). Required when building a plugin library that depends on it.
    pub export: Option<String>,
    pub span: Span,
}

/// `[build] copy` entry (v0.6.23): copies `from` (relative to the manifest
/// directory) to `to` (relative to the build output directory).
#[derive(Debug, Clone)]
pub struct CopyEntry {
    pub from: String,
    pub to: String,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct BuildSection {
    /// `[build] plugin-mode`; `dynamic` or `static`.
    pub plugin_mode: Option<String>,
    /// Default output directory for generated plugin `.dll`/`.so` (v0.6.10).
    pub plugin_output: Option<String>,
    /// External plugin directories searched in order before the project
    /// directory (v0.6.21).
    pub plugin_dirs: Vec<String>,
    /// Files copied to the output directory after a successful build
    /// (v0.6.23).
    pub copy: Vec<CopyEntry>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct Manifest {
    pub package_name: Option<String>,
    pub package_version: Option<String>,
    /// `[package] plugins_dir`: global plugin directory (tailor convention,
    /// e.g. `"~/.tailor/plugins/"`); leading `~` is expanded during
    /// resolution (v0.6.22).
    pub package_plugins_dir: Option<String>,
    pub lib: Option<LibSection>,
    pub build: Option<BuildSection>,
    pub plugins: Vec<PluginSection>,
}

fn find_table<'a>(doc: &'a TomlDoc, name: &str) -> Option<&'a TomlTable> {
    doc.tables.iter().find(|table| table.name == name)
}

fn string_entry(table: &TomlTable, key: &str) -> Option<String> {
    table.entries.iter().find_map(|entry| match &entry.value {
        TomlValue::String(value) if entry.key == key => Some(value.clone()),
        _ => None,
    })
}

fn integer_entry(table: &TomlTable, key: &str) -> Option<i64> {
    table.entries.iter().find_map(|entry| match &entry.value {
        TomlValue::Integer(value) if entry.key == key => Some(*value),
        _ => None,
    })
}

fn raw_entry<'a>(table: &'a TomlTable, key: &str) -> Option<&'a TomlEntry> {
    table.entries.iter().find(|entry| entry.key == key)
}

/// Parse and structurally validate `tess.toml`.
pub fn parse_manifest(source: &str, file: &str) -> (Option<Manifest>, Vec<AbiDiagnostic>) {
    let parser = TomlParser::new(source, file);
    let (doc, mut diagnostics) = parser.parse();

    let mut manifest = Manifest {
        package_name: None,
        package_version: None,
        package_plugins_dir: None,
        lib: None,
        build: None,
        plugins: Vec::new(),
    };

    if let Some(package) = find_table(&doc, "package") {
        manifest.package_name = string_entry(package, "name");
        manifest.package_version = string_entry(package, "version");
        // v0.6.22: `[package] plugins_dir` (tailor install convention).
        if let Some(entry) = raw_entry(package, "plugins_dir") {
            match &entry.value {
                TomlValue::String(value) if !value.is_empty() => {
                    manifest.package_plugins_dir = Some(value.clone());
                }
                TomlValue::String(_) => diagnostics.push(AbiDiagnostic::source(
                    Diagnostic::error(
                        "E9007",
                        "`[package] plugins_dir` must be a non-empty directory path",
                        entry.span,
                    ),
                    file,
                    source,
                )),
                _ => diagnostics.push(AbiDiagnostic::source(
                    Diagnostic::error(
                        "E9007",
                        "`[package] plugins_dir` must be a string",
                        entry.span,
                    ),
                    file,
                    source,
                )),
            }
        }
        if let Some(version) = &manifest.package_version {
            if version.is_empty()
                || version.contains('/')
                || version.contains('\\')
                || version.contains("..")
            {
                diagnostics.push(AbiDiagnostic::source(
                    Diagnostic::error(
                        "E9004",
                        format!(
                            "`[package] version` `{version}` must not contain path separators or `..`"
                        ),
                        package.span,
                    ),
                    file,
                    source,
                ));
            }
        }
        if manifest.package_name.is_none()
            && !diagnostics.iter().any(|d| d.diagnostic.code == "E9004")
        {
            diagnostics.push(AbiDiagnostic::source(
                Diagnostic::error("E9004", "`[package] name` is required", package.span),
                file,
                source,
            ));
        }
    }

    if let Some(lib) = find_table(&doc, "lib") {
        let kind = string_entry(lib, "kind").unwrap_or_default();
        let root = string_entry(lib, "root");
        let abi = string_entry(lib, "abi");
        let abi_version = integer_entry(lib, "abi-version");
        let mut exports = Vec::new();

        if let Some(exports_table) = find_table(&doc, "lib.exports") {
            for entry in &exports_table.entries {
                let symbol = match &entry.value {
                    TomlValue::InlineTable(values) => {
                        let mut symbol = None;
                        for (key, value) in values {
                            match (key.as_str(), value) {
                                ("symbol", TomlValue::String(text)) => symbol = Some(text.clone()),
                                ("symbol", _) => diagnostics.push(AbiDiagnostic::source(
                                    Diagnostic::error(
                                        "E9004",
                                        "`symbol` must be a string",
                                        entry.span,
                                    ),
                                    file,
                                    source,
                                )),
                                (other, _) => diagnostics.push(AbiDiagnostic::source(
                                    Diagnostic::error(
                                        "E9004",
                                        format!("unknown export key `{other}` in `[lib.exports]`"),
                                        entry.span,
                                    ),
                                    file,
                                    source,
                                )),
                            }
                        }
                        symbol
                    }
                    _ => {
                        diagnostics.push(AbiDiagnostic::source(
                            Diagnostic::error(
                                "E9004",
                                "export entries must be inline tables, e.g. `add = { symbol = \"...\" }`",
                                entry.span,
                            ),
                            file,
                            source,
                        ));
                        None
                    }
                };
                exports.push(ExportEntry {
                    name: entry.key.clone(),
                    symbol,
                    span: entry.span,
                });
            }
        }

        // Unknown keys in `[lib]` are errors.
        for entry in &lib.entries {
            if !matches!(entry.key.as_str(), "kind" | "root" | "abi" | "abi-version") {
                diagnostics.push(AbiDiagnostic::source(
                    Diagnostic::error(
                        "E9004",
                        format!("unknown key `{}` in `[lib]`", entry.key),
                        entry.span,
                    ),
                    file,
                    source,
                ));
            }
        }

        manifest.lib = Some(LibSection {
            kind,
            root,
            abi,
            abi_version,
            exports,
        });
    }

    // `[build]` (M12B): project default plugin build mode.
    if let Some(build) = find_table(&doc, "build") {
        for entry in &build.entries {
            if !matches!(
                entry.key.as_str(),
                "plugin-mode" | "plugin-output" | "plugin-dirs" | "copy"
            ) {
                diagnostics.push(AbiDiagnostic::source(
                    Diagnostic::error(
                        "E9004",
                        format!("unknown key `{}` in `[build]`", entry.key),
                        entry.span,
                    ),
                    file,
                    source,
                ));
            }
        }
        let plugin_mode = string_entry(build, "plugin-mode");
        if let Some(mode) = &plugin_mode {
            if mode != "dynamic" && mode != "static" {
                diagnostics.push(AbiDiagnostic::source(
                    Diagnostic::error(
                        "E9008",
                        format!(
                            "`[build] plugin-mode` must be `dynamic` or `static`, found `{mode}`"
                        ),
                        build.span,
                    ),
                    file,
                    source,
                ));
            }
        }
        let plugin_output = string_entry(build, "plugin-output");
        if let Some(output) = &plugin_output {
            if output.is_empty()
                || output.starts_with('/')
                || output.starts_with('\\')
                || output.contains("..")
            {
                diagnostics.push(AbiDiagnostic::source(
                    Diagnostic::error(
                        "E9007",
                        format!(
                            "`[build] plugin-output` `{output}` must be a relative directory that does not escape its directory"
                        ),
                        build.span,
                    ),
                    file,
                    source,
                ));
            }
        }
        let mut plugin_dirs: Vec<String> = Vec::new();
        if let Some(entry) = raw_entry(build, "plugin-dirs") {
            match &entry.value {
                TomlValue::Array(values) => {
                    for value in values {
                        match value {
                            TomlValue::String(text) => {
                                if text.is_empty() {
                                    diagnostics.push(AbiDiagnostic::source(
                                        Diagnostic::error(
                                            "E9007",
                                            "`[build] plugin-dirs` entries must be non-empty directory paths",
                                            entry.span,
                                        ),
                                        file,
                                        source,
                                    ));
                                } else {
                                    plugin_dirs.push(text.clone());
                                }
                            }
                            _ => diagnostics.push(AbiDiagnostic::source(
                                Diagnostic::error(
                                    "E9007",
                                    "`[build] plugin-dirs` must be an array of directory strings",
                                    entry.span,
                                ),
                                file,
                                source,
                            )),
                        }
                    }
                }
                _ => diagnostics.push(AbiDiagnostic::source(
                    Diagnostic::error(
                        "E9007",
                        "`[build] plugin-dirs` must be an array of directory strings",
                        entry.span,
                    ),
                    file,
                    source,
                )),
            }
        }
        // v0.6.23: `[build] copy = [{ from = "...", to = "..." }]`.
        let mut copy: Vec<CopyEntry> = Vec::new();
        if let Some(entry) = raw_entry(build, "copy") {
            match &entry.value {
                TomlValue::Array(values) => {
                    for value in values {
                        let TomlValue::InlineTable(fields) = value else {
                            diagnostics.push(AbiDiagnostic::source(
                                Diagnostic::error(
                                    "E9007",
                                    "`[build] copy` entries must be inline tables, e.g. `{ from = \"...\", to = \"...\" }`",
                                    entry.span,
                                ),
                                file,
                                source,
                            ));
                            continue;
                        };
                        let mut from: Option<String> = None;
                        let mut to: Option<String> = None;
                        let mut shape_ok = true;
                        for (key, value) in fields {
                            match key.as_str() {
                                "from" | "to" => match value {
                                    TomlValue::String(text) => {
                                        if key == "from" {
                                            from = Some(text.clone());
                                        } else {
                                            to = Some(text.clone());
                                        }
                                    }
                                    _ => {
                                        shape_ok = false;
                                        diagnostics.push(AbiDiagnostic::source(
                                            Diagnostic::error(
                                                "E9007",
                                                format!("`[build] copy` `{key}` must be a string"),
                                                entry.span,
                                            ),
                                            file,
                                            source,
                                        ));
                                    }
                                },
                                other => {
                                    shape_ok = false;
                                    diagnostics.push(AbiDiagnostic::source(
                                        Diagnostic::error(
                                            "E9004",
                                            format!("unknown key `{other}` in `[build] copy`"),
                                            entry.span,
                                        ),
                                        file,
                                        source,
                                    ));
                                }
                            }
                        }
                        let mut valid = shape_ok;
                        for (key, value) in [("from", &from), ("to", &to)] {
                            match value {
                                None => {
                                    valid = false;
                                    diagnostics.push(AbiDiagnostic::source(
                                        Diagnostic::error(
                                            "E9007",
                                            format!("`[build] copy` entry requires `{key}`"),
                                            entry.span,
                                        ),
                                        file,
                                        source,
                                    ));
                                }
                                Some(text) => {
                                    if text.is_empty()
                                        || text.starts_with('/')
                                        || text.starts_with('\\')
                                        || text.contains("..")
                                        || text.contains(':')
                                    {
                                        valid = false;
                                        diagnostics.push(AbiDiagnostic::source(
                                            Diagnostic::error(
                                                "E9007",
                                                format!(
                                                    "`[build] copy` `{key}` `{text}` must be a relative path that does not escape its directory"
                                                ),
                                                entry.span,
                                            ),
                                            file,
                                            source,
                                        ));
                                    }
                                }
                            }
                        }
                        if valid {
                            if let (Some(from), Some(to)) = (from, to) {
                                copy.push(CopyEntry {
                                    from,
                                    to,
                                    span: entry.span,
                                });
                            }
                        }
                    }
                }
                _ => diagnostics.push(AbiDiagnostic::source(
                    Diagnostic::error(
                        "E9007",
                        "`[build] copy` must be an array of `{ from = \"...\", to = \"...\" }` entries",
                        entry.span,
                    ),
                    file,
                    source,
                )),
            }
        }
        manifest.build = Some(BuildSection {
            plugin_mode,
            plugin_output,
            plugin_dirs,
            copy,
            span: build.span,
        });
    }

    // `[plugins.<alias>]`
    for table in &doc.tables {
        if let Some(alias) = table.name.strip_prefix("plugins.") {
            if !alias.contains('.') && valid_package_name(alias) {
                for entry in &table.entries {
                    if !matches!(
                        entry.key.as_str(),
                        "abi" | "source" | "tlb" | "mode" | "sha256" | "output" | "export"
                    ) {
                        diagnostics.push(AbiDiagnostic::source(
                            Diagnostic::error(
                                "E9004",
                                format!("unknown key `{}` in `[plugins.{alias}]`", entry.key),
                                entry.span,
                            ),
                            file,
                            source,
                        ));
                    }
                }
                let source_path = string_entry(table, "source");
                if let Some(path) = &source_path {
                    if path.starts_with('/')
                        || path.starts_with('\\')
                        || path.contains("..")
                        || !path.ends_with(".tess")
                    {
                        diagnostics.push(AbiDiagnostic::source(
                            Diagnostic::error(
                                "E9007",
                                format!(
                                    "plugin `{alias}` `source` `{path}` must be a relative `.tess` file that does not escape its directory"
                                ),
                                table.span,
                            ),
                            file,
                            source,
                        ));
                    }
                }
                let tlb_path = string_entry(table, "tlb");
                if let Some(path) = &tlb_path {
                    if path.starts_with('/')
                        || path.starts_with('\\')
                        || path.contains("..")
                        || !path.ends_with(".tlb")
                    {
                        diagnostics.push(AbiDiagnostic::source(
                            Diagnostic::error(
                                "E9007",
                                format!(
                                    "plugin `{alias}` `tlb` `{path}` must be a relative `.tlb` file that does not escape its directory"
                                ),
                                table.span,
                            ),
                            file,
                            source,
                        ));
                    }
                }
                let output_path = string_entry(table, "output");
                if let Some(output) = &output_path {
                    if output.is_empty()
                        || output.starts_with('/')
                        || output.starts_with('\\')
                        || output.contains("..")
                    {
                        diagnostics.push(AbiDiagnostic::source(
                            Diagnostic::error(
                                "E9007",
                                format!(
                                    "plugin `{alias}` `output` `{output}` must be a relative directory that does not escape its directory"
                                ),
                                table.span,
                            ),
                            file,
                            source,
                        ));
                    }
                }
                let export = string_entry(table, "export");
                if let Some(value) = &export {
                    if value != "static" && value != "dynamic" {
                        diagnostics.push(AbiDiagnostic::source(
                            Diagnostic::error(
                                "E9008",
                                format!(
                                    "plugin `{alias}` `export` must be `static` or `dynamic`, found `{value}`"
                                ),
                                table.span,
                            ),
                            file,
                            source,
                        ));
                    }
                }
                manifest.plugins.push(PluginSection {
                    alias: alias.to_string(),
                    abi: string_entry(table, "abi"),
                    source: source_path,
                    tlb: tlb_path,
                    sha256: string_entry(table, "sha256"),
                    mode: string_entry(table, "mode"),
                    output: output_path,
                    export,
                    span: table.span,
                });
            } else {
                diagnostics.push(AbiDiagnostic::source(
                    Diagnostic::error(
                        "E9004",
                        format!("invalid plugin alias `{alias}` (expected `[a-z][a-z0-9_]*`)"),
                        table.span,
                    ),
                    file,
                    source,
                ));
            }
        }
    }

    // Plugin entries are validated structurally (`E9005`). M12 owns the
    // loader; v0.3 only accepts `mode = "lazy"` and manifest-relative paths.
    for plugin in &manifest.plugins {
        match plugin.mode.as_deref() {
            None | Some("lazy") => {}
            Some(other) => diagnostics.push(AbiDiagnostic::source(
                Diagnostic::error(
                    "E9005",
                    format!(
                        "plugin `{}` has unsupported mode `{other}`; v0.3 only supports `lazy`",
                        plugin.alias
                    ),
                    plugin.span,
                ),
                file,
                source,
            )),
        }
        if plugin.abi.as_deref().unwrap_or("").is_empty() && plugin.tlb.is_none() {
            diagnostics.push(AbiDiagnostic::source(
                Diagnostic::error(
                    "E9005",
                    format!(
                        "plugin `{}` is missing `abi` (a `.tessabi.json` path)",
                        plugin.alias
                    ),
                    plugin.span,
                ),
                file,
                source,
            ));
        } else if !plugin.abi.as_deref().unwrap_or("").is_empty()
            && !plugin
                .abi
                .as_deref()
                .unwrap_or("")
                .ends_with(".tessabi.json")
        {
            diagnostics.push(AbiDiagnostic::source(
                Diagnostic::error(
                    "E9005",
                    format!(
                        "plugin `{}` `abi` must point to a `.tessabi.json` file",
                        plugin.alias
                    ),
                    plugin.span,
                ),
                file,
                source,
            ));
        }
    }

    // Reject tables we do not recognise outright, so typos cannot silently
    // weaken the contract.
    for table in &doc.tables {
        let name = table.name.as_str();
        if name.is_empty()
            || name == "package"
            || name == "lib"
            || name == "lib.exports"
            || name == "build"
            || name.starts_with("plugins.")
        {
            continue;
        }
        if name == "dependencies" {
            // v0.3 accepts an empty dependencies table for hosts.
            if !table.entries.is_empty() {
                diagnostics.push(AbiDiagnostic::source(
                    Diagnostic::error(
                        "E9004",
                        "`[dependencies]` entries are not supported in v0.3",
                        table.span,
                    ),
                    file,
                    source,
                ));
            }
            continue;
        }
        diagnostics.push(AbiDiagnostic::source(
            Diagnostic::error("E9004", format!("unknown table `[{name}]`"), table.span),
            file,
            source,
        ));
    }

    (Some(manifest), diagnostics)
}

/// Validate the manifest against the parsed program and build the export list.
pub fn validate_lib(
    manifest: &Manifest,
    program: &Program,
    manifest_file: &str,
    manifest_source: &str,
    source_file: &str,
    source: &str,
) -> (Vec<ExportInfo>, Vec<StructLayout>, Vec<AbiDiagnostic>) {
    let mut diagnostics = Vec::new();
    let package = manifest.package_name.clone().unwrap_or_default();
    let Some(lib) = manifest.lib.as_ref() else {
        diagnostics.push(AbiDiagnostic::source(
            Diagnostic::error("E9006", "missing `[lib]` section", Span::default()),
            manifest_file,
            manifest_source,
        ));
        return (Vec::new(), Vec::new(), diagnostics);
    };

    if lib.kind != "cdylib" {
        diagnostics.push(AbiDiagnostic::source(
            Diagnostic::error(
                "E9006",
                format!("`[lib] kind` must be `cdylib`, found `{}`", lib.kind),
                Span::default(),
            ),
            manifest_file,
            manifest_source,
        ));
    }
    if lib.abi.as_deref() != Some("c") {
        diagnostics.push(AbiDiagnostic::source(
            Diagnostic::error("E9006", "`[lib] abi` must be `c`", Span::default()),
            manifest_file,
            manifest_source,
        ));
    }
    match lib.abi_version {
        Some(version) if version > 0 => {}
        _ => diagnostics.push(AbiDiagnostic::source(
            Diagnostic::error(
                "E9006",
                "`[lib] abi-version` must be a positive integer",
                Span::default(),
            ),
            manifest_file,
            manifest_source,
        )),
    }
    if lib.root.as_deref().unwrap_or("").is_empty() {
        diagnostics.push(AbiDiagnostic::source(
            Diagnostic::error("E9006", "`[lib] root` is required", Span::default()),
            manifest_file,
            manifest_source,
        ));
    }
    if !valid_package_name(&package) {
        diagnostics.push(AbiDiagnostic::source(
            Diagnostic::error(
                "E9004",
                "`[package] name` must match `[a-z][a-z0-9_]*`",
                Span::default(),
            ),
            manifest_file,
            manifest_source,
        ));
    }

    let functions: HashMap<&str, &FnDecl> = program
        .decls
        .iter()
        .filter_map(|decl| match decl {
            Decl::Fn(function) => Some((function.name.name.as_str(), function)),
            _ => None,
        })
        .collect();
    let structs_by_name: HashMap<&str, &StructDecl> = program
        .decls
        .iter()
        .filter_map(|decl| match decl {
            Decl::Struct(decl) => Some((decl.name.name.as_str(), decl)),
            _ => None,
        })
        .collect();
    let aliases: HashMap<&str, &TypeExpr> = program
        .decls
        .iter()
        .filter_map(|decl| match decl {
            Decl::TypeAlias(decl) => Some((decl.name.name.as_str(), &decl.ty)),
            _ => None,
        })
        .collect();

    let mut exports = Vec::new();
    let mut symbols: BTreeMap<String, String> = BTreeMap::new();
    let mut used_structs: BTreeMap<String, ()> = BTreeMap::new();

    for entry in &lib.exports {
        let Some(function) = functions.get(entry.name.as_str()) else {
            diagnostics.push(AbiDiagnostic::source(
                Diagnostic::error(
                    "E9001",
                    format!(
                        "export target `{}` is not a free function in the root module",
                        entry.name
                    ),
                    entry.span,
                ),
                manifest_file,
                manifest_source,
            ));
            continue;
        };
        if function.visibility != Visibility::Public {
            diagnostics.push(AbiDiagnostic::source(
                Diagnostic::error(
                    "E9001",
                    format!("export target `{}` must be `pub`", entry.name),
                    function.name.span,
                ),
                source_file,
                source,
            ));
            continue;
        }
        if function.generics.is_some() || function.where_clause.is_some() {
            diagnostics.push(AbiDiagnostic::source(
                Diagnostic::error(
                    "E9001",
                    format!("export target `{}` must not be generic", entry.name),
                    function.name.span,
                ),
                source_file,
                source,
            ));
            continue;
        }

        let mut types = TypeResolver {
            structs: &structs_by_name,
            aliases: &aliases,
            source_file,
            source,
            diagnostics: Vec::new(),
        };

        let mut params = Vec::new();
        for param in &function.params {
            let Some(ty_expr) = &param.ty else {
                diagnostics.push(AbiDiagnostic::source(
                    Diagnostic::error(
                        "E9002",
                        "exported parameters must have an explicit type",
                        param.span,
                    ),
                    source_file,
                    source,
                ));
                continue;
            };
            let resolved = types.resolve(ty_expr);
            let Some(ty) = resolved else { continue };
            if let Err(message) = check_param_ty(&ty) {
                diagnostics.push(AbiDiagnostic::source(
                    Diagnostic::error(
                        "E9002",
                        format!(
                            "FFI-unsafe type `{}` in exported function `{}`: {message}",
                            tess_type(&ty),
                            entry.name
                        ),
                        ty_expr.span,
                    ),
                    source_file,
                    source,
                ));
                continue;
            }
            if let Some(name) = struct_ref_name(&ty) {
                used_structs.insert(name, ());
            }
            if let AbiTy::Slice(elem) = &ty {
                if !is_scalar(elem) {
                    diagnostics.push(AbiDiagnostic::source(
                        Diagnostic::error(
                            "E9002",
                            "slice elements in exported parameters must be FFI-safe scalars",
                            ty_expr.span,
                        ),
                        source_file,
                        source,
                    ));
                }
            }
            params.push(ParamInfo {
                name: param.name.name.clone(),
                tess_type: tess_type(&ty),
                abi: abi_c_type(&ty),
                ty,
            });
        }

        let ret_expr = &function.ret;
        let resolved_ret = types.resolve(ret_expr);
        let mut ret_ty = AbiTy::Unit;
        if let Some(ty) = resolved_ret {
            match check_ret_ty(&ty) {
                Ok(()) => ret_ty = ty,
                Err(message) => {
                    diagnostics.push(AbiDiagnostic::source(
                        Diagnostic::error(
                            "E9002",
                            format!(
                                "FFI-unsafe return type `{}` in exported function `{}`: {message}",
                                tess_type(&ty),
                                entry.name
                            ),
                            ret_expr.span,
                        ),
                        source_file,
                        source,
                    ));
                }
            }
            if let AbiTy::Result(ok, _) = &ret_ty {
                if let AbiTy::Array(elem) = ok.as_ref() {
                    if !is_scalar(elem) {
                        diagnostics.push(AbiDiagnostic::source(
                            Diagnostic::error(
                                "E9002",
                                "array elements in exported returns must be FFI-safe scalars",
                                ret_expr.span,
                            ),
                            source_file,
                            source,
                        ));
                    }
                }
                if let Some(name) = struct_ref_name(ok) {
                    used_structs.insert(name, ());
                }
            } else if let AbiTy::Array(elem) = &ret_ty {
                if !is_scalar(elem) {
                    diagnostics.push(AbiDiagnostic::source(
                        Diagnostic::error(
                            "E9002",
                            "array elements in exported returns must be FFI-safe scalars",
                            ret_expr.span,
                        ),
                        source_file,
                        source,
                    ));
                }
            } else if let Some(name) = struct_ref_name(&ret_ty) {
                used_structs.insert(name, ());
            }
        }

        let symbol = entry
            .symbol
            .clone()
            .unwrap_or_else(|| format!("tess_{package}_{}", entry.name));
        if entry.symbol.is_none() && !valid_package_name(&package) {
            // Already reported above; skip duplicate noise.
        }
        if !valid_symbol(&symbol) {
            diagnostics.push(AbiDiagnostic::source(
                Diagnostic::error(
                    "E9003",
                    format!("invalid export symbol `{symbol}` (expected `[A-Za-z_][A-Za-z0-9_]*`)"),
                    entry.span,
                ),
                manifest_file,
                manifest_source,
            ));
        } else if symbol.starts_with("tess_abi_") {
            diagnostics.push(AbiDiagnostic::source(
                Diagnostic::error(
                    "E9003",
                    format!("export symbol `{symbol}` uses the reserved `tess_abi_` prefix"),
                    entry.span,
                ),
                manifest_file,
                manifest_source,
            ));
        } else if let Some(previous) = symbols.insert(symbol.clone(), entry.name.clone()) {
            diagnostics.push(AbiDiagnostic::source(
                Diagnostic::error(
                    "E9003",
                    format!("duplicate export symbol `{symbol}` (also used by `{previous}`)"),
                    entry.span,
                ),
                manifest_file,
                manifest_source,
            ));
        }

        diagnostics.append(&mut types.diagnostics);
        exports.push(ExportInfo {
            symbol,
            tess_name: entry.name.clone(),
            params,
            ret: ret_ty,
        });
    }

    let mut structs = Vec::new();
    for name in used_structs.keys() {
        if let Some(decl) = structs_by_name.get(name.as_str()) {
            match layout_struct(
                decl,
                &structs_by_name,
                &aliases,
                source_file,
                source,
                &mut diagnostics,
            ) {
                Some(layout) => structs.push(layout),
                None => {}
            }
        }
    }
    structs.sort_by(|a, b| a.name.cmp(&b.name));
    exports.sort_by(|a, b| a.tess_name.cmp(&b.tess_name));

    (exports, structs, diagnostics)
}

// ---------------------------------------------------------------------------
// FFI type model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum AbiTy {
    Unit,
    /// Marker for the built-in `Error` type; only valid as a `Result` error.
    Error,
    Bool,
    Char,
    Int(IntTy),
    Float(FloatTy),
    StrRef,
    Slice(Box<AbiTy>),
    StructRef {
        name: String,
        mutable: bool,
    },
    StrOwned,
    Array(Box<AbiTy>),
    Result(Box<AbiTy>, Box<AbiTy>),
}

#[derive(Debug, Clone)]
pub struct ParamInfo {
    pub name: String,
    pub ty: AbiTy,
    pub tess_type: String,
    pub abi: String,
}

#[derive(Debug, Clone)]
pub struct ExportInfo {
    pub symbol: String,
    pub tess_name: String,
    pub params: Vec<ParamInfo>,
    pub ret: AbiTy,
}

#[derive(Debug, Clone)]
pub struct FieldLayout {
    pub name: String,
    pub ty: AbiTy,
    pub tess_type: String,
    pub abi: String,
    pub offset: u64,
    pub size: u64,
    pub align: u64,
}

#[derive(Debug, Clone)]
pub struct StructLayout {
    pub name: String,
    pub size: u64,
    pub align: u64,
    pub fields: Vec<FieldLayout>,
}

fn is_scalar(ty: &AbiTy) -> bool {
    matches!(
        ty,
        AbiTy::Bool | AbiTy::Char | AbiTy::Int(_) | AbiTy::Float(_)
    )
}

fn struct_ref_name(ty: &AbiTy) -> Option<String> {
    match ty {
        AbiTy::StructRef { name, .. } => Some(name.clone()),
        _ => None,
    }
}

fn check_param_ty(ty: &AbiTy) -> Result<(), String> {
    match ty {
        AbiTy::Unit => Err("Unit cannot be a parameter".to_string()),
        AbiTy::Error => Err("`Error` is not allowed as a parameter".to_string()),
        AbiTy::Bool | AbiTy::Char | AbiTy::Int(_) | AbiTy::Float(_) => Ok(()),
        AbiTy::StrRef => Ok(()),
        AbiTy::Slice(elem) if is_scalar(elem) => Ok(()),
        AbiTy::Slice(_) => Err("slice elements must be scalars".to_string()),
        AbiTy::StructRef { .. } => Ok(()),
        AbiTy::StrOwned => Err("pass `&String` instead of `String` by value".to_string()),
        AbiTy::Array(_) => Err("pass `&[T]` instead of `[T]` by value".to_string()),
        AbiTy::Result(_, _) => Err("`Result` is not allowed as a parameter".to_string()),
    }
}

fn check_ret_ty(ty: &AbiTy) -> Result<(), String> {
    match ty {
        AbiTy::Unit | AbiTy::Bool | AbiTy::Char | AbiTy::Int(_) | AbiTy::Float(_) => Ok(()),
        AbiTy::Error => Err("`Error` must be wrapped in `Result<T, Error>`".to_string()),
        AbiTy::StrOwned => Ok(()),
        AbiTy::Array(elem) if is_scalar(elem) => Ok(()),
        AbiTy::Array(_) => Err("array elements must be scalars".to_string()),
        AbiTy::Result(ok, _) => match check_ret_ty(ok) {
            Ok(()) => Ok(()),
            Err(message) => Err(format!("`Result` payload is not FFI-safe: {message}")),
        },
        AbiTy::StrRef => Err("references cannot be returned; return `String` instead".to_string()),
        AbiTy::Slice(_) => Err("references cannot be returned; return `[T]` instead".to_string()),
        AbiTy::StructRef { .. } => {
            Err("return the struct by pointer is not supported in v0.3".to_string())
        }
    }
}

pub(crate) fn tess_type(ty: &AbiTy) -> String {
    match ty {
        AbiTy::Unit => "Unit".to_string(),
        AbiTy::Error => "Error".to_string(),
        AbiTy::Bool => "Bool".to_string(),
        AbiTy::Char => "Char".to_string(),
        AbiTy::Int(int) => int.name().to_string(),
        AbiTy::Float(float) => float.name().to_string(),
        AbiTy::StrRef => "&String".to_string(),
        AbiTy::Slice(elem) => format!("&[{}]", tess_type(elem)),
        AbiTy::StructRef { name, mutable } => {
            if *mutable {
                format!("&var {name}")
            } else {
                format!("&{name}")
            }
        }
        AbiTy::StrOwned => "String".to_string(),
        AbiTy::Array(elem) => format!("[{}]", tess_type(elem)),
        AbiTy::Result(ok, err) => format!("Result<{}, {}>", tess_type(ok), tess_type(err)),
    }
}

pub(crate) fn abi_c_type(ty: &AbiTy) -> String {
    match ty {
        AbiTy::Unit | AbiTy::Error => "void".to_string(),
        AbiTy::Bool => "uint8_t".to_string(),
        AbiTy::Char => "uint32_t".to_string(),
        AbiTy::Int(IntTy::I8) => "int8_t".to_string(),
        AbiTy::Int(IntTy::I16) => "int16_t".to_string(),
        AbiTy::Int(IntTy::I32) => "int32_t".to_string(),
        AbiTy::Int(IntTy::I64) => "int64_t".to_string(),
        AbiTy::Int(IntTy::U8) => "uint8_t".to_string(),
        AbiTy::Int(IntTy::U16) => "uint16_t".to_string(),
        AbiTy::Int(IntTy::U32) => "uint32_t".to_string(),
        AbiTy::Int(IntTy::U64) => "uint64_t".to_string(),
        AbiTy::Float(FloatTy::F32) => "float".to_string(),
        AbiTy::Float(FloatTy::F64) => "double".to_string(),
        AbiTy::StrRef => "TessStrView".to_string(),
        AbiTy::Slice(_) => "TessSliceView".to_string(),
        AbiTy::StructRef { name, mutable } => {
            if *mutable {
                format!("{name} *")
            } else {
                format!("const {name} *")
            }
        }
        AbiTy::StrOwned => "TessString*".to_string(),
        AbiTy::Array(_) => "TessArray*".to_string(),
        AbiTy::Result(_, _) => "TessStatus".to_string(),
    }
}

pub(crate) fn internal_c_type(ty: &AbiTy) -> String {
    match ty {
        AbiTy::Unit | AbiTy::Error => "void".to_string(),
        AbiTy::Bool => "_Bool".to_string(),
        AbiTy::Char => "uint32_t".to_string(),
        AbiTy::Int(IntTy::I8) => "int8_t".to_string(),
        AbiTy::Int(IntTy::I16) => "int16_t".to_string(),
        AbiTy::Int(IntTy::I32) => "int32_t".to_string(),
        AbiTy::Int(IntTy::I64) => "int64_t".to_string(),
        AbiTy::Int(IntTy::U8) => "uint8_t".to_string(),
        AbiTy::Int(IntTy::U16) => "uint16_t".to_string(),
        AbiTy::Int(IntTy::U32) => "uint32_t".to_string(),
        AbiTy::Int(IntTy::U64) => "uint64_t".to_string(),
        AbiTy::Float(FloatTy::F32) => "float".to_string(),
        AbiTy::Float(FloatTy::F64) => "double".to_string(),
        // Internal Tess ABI: `&String` is a pointer to a slot holding the
        // `TessStr*`; composite references (`&[T]`, `&Struct`) are the direct
        // pointer to the aggregate.
        AbiTy::StrRef => "TessString**".to_string(),
        AbiTy::StrOwned => "TessString*".to_string(),
        AbiTy::Slice(_) => "TessArray*".to_string(),
        AbiTy::Array(_) => "TessArray*".to_string(),
        AbiTy::StructRef { name, .. } => format!("{name}*"),
        AbiTy::Result(_, _) => "void*".to_string(),
    }
}

struct TypeResolver<'a> {
    structs: &'a HashMap<&'a str, &'a StructDecl>,
    aliases: &'a HashMap<&'a str, &'a TypeExpr>,
    source_file: &'a str,
    source: &'a str,
    diagnostics: Vec<AbiDiagnostic>,
}

impl<'a> TypeResolver<'a> {
    fn error(&mut self, message: impl Into<String>, span: Span) {
        self.diagnostics.push(AbiDiagnostic::source(
            Diagnostic::error("E9002", message, span),
            self.source_file,
            self.source,
        ));
    }

    fn resolve(&mut self, expr: &TypeExpr) -> Option<AbiTy> {
        self.resolve_inner(expr, 0)
    }

    fn resolve_inner(&mut self, expr: &TypeExpr, depth: usize) -> Option<AbiTy> {
        if depth > 32 {
            self.error("type is too deeply nested", expr.span);
            return None;
        }
        match &expr.kind {
            TypeExprKind::Unit => Some(AbiTy::Unit),
            TypeExprKind::Ref { mutable, ty } => match self.resolve_inner(ty, depth + 1)? {
                AbiTy::StrOwned => Some(AbiTy::StrRef),
                AbiTy::Array(elem) => Some(AbiTy::Slice(elem)),
                AbiTy::StructRef { name, .. } => Some(AbiTy::StructRef {
                    name,
                    mutable: *mutable,
                }),
                other => {
                    self.error(
                        format!(
                            "references are only supported for `String`, arrays and structs; found `&{}`",
                            tess_type(&other)
                        ),
                        expr.span,
                    );
                    None
                }
            },
            TypeExprKind::Array { elem, len } => {
                if len.is_some() {
                    self.error(
                        "fixed-size arrays are not supported in export signatures",
                        expr.span,
                    );
                    return None;
                }
                let elem = self.resolve_inner(elem, depth + 1)?;
                Some(AbiTy::Array(Box::new(elem)))
            }
            TypeExprKind::Option(_) => {
                self.error("`Option` is not supported in export signatures", expr.span);
                None
            }
            TypeExprKind::Fn { .. } => {
                self.error(
                    "function values are not supported in export signatures",
                    expr.span,
                );
                None
            }
            TypeExprKind::Path { path, args } => {
                let name = path
                    .last()
                    .map(|segment| segment.name.as_str())
                    .unwrap_or("");
                if args.is_empty() {
                    if let Some(alias) = self.aliases.get(name) {
                        let alias = *alias;
                        return self.resolve_inner(alias, depth + 1);
                    }
                    match name {
                        "Unit" => return Some(AbiTy::Unit),
                        "Bool" => return Some(AbiTy::Bool),
                        "Char" => return Some(AbiTy::Char),
                        "String" => return Some(AbiTy::StrOwned),
                        "Int" => return Some(AbiTy::Int(IntTy::I64)),
                        "Float32" => return Some(AbiTy::Float(FloatTy::F32)),
                        "Float64" => return Some(AbiTy::Float(FloatTy::F64)),
                        "Error" => return Some(AbiTy::Error),
                        _ => {}
                    }
                    if let Some(int) = IntTy::from_name(name) {
                        return Some(AbiTy::Int(int));
                    }
                    if self.structs.contains_key(name) {
                        return Some(AbiTy::StructRef {
                            name: name.to_string(),
                            mutable: false,
                        });
                    }
                    self.error(
                        format!("FFI-unsafe type `{name}` in export signature"),
                        expr.span,
                    );
                    return None;
                }
                match name {
                    "Result" if args.len() == 2 => {
                        let ok = self.resolve_inner(&args[0], depth + 1)?;
                        let err = self.resolve_inner(&args[1], depth + 1)?;
                        if !matches!(err, AbiTy::Error) {
                            self.error(
                                "`Result` error type must be the built-in `Error`",
                                expr.span,
                            );
                            return None;
                        }
                        return Some(AbiTy::Result(Box::new(ok), Box::new(err)));
                    }
                    "Option" => {
                        self.error("`Option` is not supported in export signatures", expr.span);
                        return None;
                    }
                    _ => {}
                }
                self.error(
                    format!(
                        "generic or compound type `{name}` is not supported in export signatures"
                    ),
                    expr.span,
                );
                None
            }
            TypeExprKind::Error => None,
        }
    }
}

fn layout_struct(
    decl: &StructDecl,
    structs: &HashMap<&str, &StructDecl>,
    aliases: &HashMap<&str, &TypeExpr>,
    source_file: &str,
    source: &str,
    diagnostics: &mut Vec<AbiDiagnostic>,
) -> Option<StructLayout> {
    let mut fields = Vec::new();
    let mut offset = 0u64;
    let mut max_align = 1u64;
    for field in &decl.fields {
        let mut resolver = TypeResolver {
            structs,
            aliases,
            source_file,
            source,
            diagnostics: Vec::new(),
        };
        let resolved = resolver.resolve(&field.ty);
        diagnostics.append(&mut resolver.diagnostics);
        let ty = resolved?;
        if !is_scalar(&ty) {
            diagnostics.push(AbiDiagnostic::source(
                Diagnostic::error(
                    "E9002",
                    format!(
                        "FFI-unsafe field `{}` in struct `{}`: only scalar fields are allowed",
                        field.name.name, decl.name.name
                    ),
                    field.span,
                ),
                source_file,
                source,
            ));
            return None;
        }
        let (size, align) = scalar_layout(&ty);
        offset = align_up(offset, align);
        fields.push(FieldLayout {
            name: field.name.name.clone(),
            tess_type: tess_type(&ty),
            abi: abi_c_type(&ty),
            ty,
            offset,
            size,
            align,
        });
        offset += size;
        max_align = max_align.max(align);
    }
    if fields.is_empty() {
        diagnostics.push(AbiDiagnostic::source(
            Diagnostic::error(
                "E9002",
                format!(
                    "empty struct `{}` cannot cross the FFI boundary",
                    decl.name.name
                ),
                decl.span,
            ),
            source_file,
            source,
        ));
        return None;
    }
    let size = align_up(offset, max_align);
    Some(StructLayout {
        name: decl.name.name.clone(),
        size,
        align: max_align,
        fields,
    })
}

fn scalar_layout(ty: &AbiTy) -> (u64, u64) {
    match ty {
        AbiTy::Bool => (1, 1),
        AbiTy::Char => (4, 4),
        AbiTy::Int(int) => {
            let size = (int_bits(*int) / 8) as u64;
            (size, size.max(1))
        }
        AbiTy::Float(FloatTy::F32) => (4, 4),
        AbiTy::Float(FloatTy::F64) => (8, 8),
        _ => (8, 8),
    }
}

fn int_bits(int: IntTy) -> u32 {
    match int {
        IntTy::I8 | IntTy::U8 => 8,
        IntTy::I16 | IntTy::U16 => 16,
        IntTy::I32 | IntTy::U32 => 32,
        IntTy::I64 | IntTy::U64 => 64,
    }
}

fn align_up(offset: u64, align: u64) -> u64 {
    if align <= 1 {
        offset
    } else {
        (offset + align - 1) / align * align
    }
}

// ---------------------------------------------------------------------------
// JSON model (deterministic, ordered)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Integer(i64),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    pub fn render(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, 0);
        out
    }

    fn write(&self, out: &mut String, indent: usize) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
            Json::Integer(value) => {
                let _ = write!(out, "{value}");
            }
            Json::String(value) => out.push_str(&json::quoted(value)),
            Json::Array(values) => {
                if values.is_empty() {
                    out.push_str("[]");
                    return;
                }
                out.push_str("[\n");
                for (index, value) in values.iter().enumerate() {
                    indent_by(out, indent + 1);
                    value.write(out, indent + 1);
                    if index + 1 < values.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                indent_by(out, indent);
                out.push(']');
            }
            Json::Object(entries) => {
                if entries.is_empty() {
                    out.push_str("{}");
                    return;
                }
                out.push_str("{\n");
                for (index, (key, value)) in entries.iter().enumerate() {
                    indent_by(out, indent + 1);
                    out.push_str(&json::quoted(key));
                    out.push_str(": ");
                    value.write(out, indent + 1);
                    if index + 1 < entries.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                indent_by(out, indent);
                out.push('}');
            }
        }
    }

    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(entries) => {
                entries
                    .iter()
                    .find_map(|(name, value)| if name == key { Some(value) } else { None })
            }
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Json::String(value) => Some(value),
            _ => None,
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Integer(value) => Some(*value),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Array(values) => Some(values),
            _ => None,
        }
    }
}

fn indent_by(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push_str("  ");
    }
}

/// FNV-1a 64-bit hash over the canonical (hash-free) JSON.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

// ---------------------------------------------------------------------------
// Artifacts
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct AbiArtifacts {
    pub package_name: String,
    pub abi_version: i64,
    pub hash: String,
    pub abi_header: String,
    pub header_file_name: String,
    pub header: String,
    pub manifest_file_name: String,
    pub manifest_json: String,
    pub export_c: String,
    pub info_c: String,
    pub exports: Vec<ExportInfo>,
    pub structs: Vec<StructLayout>,
}

fn json_type_export(export: &ExportInfo) -> Json {
    let params = export
        .params
        .iter()
        .map(|param| {
            Json::Object(vec![
                ("name".to_string(), Json::String(param.name.clone())),
                ("type".to_string(), Json::String(param.tess_type.clone())),
                ("abi".to_string(), Json::String(param.abi.clone())),
            ])
        })
        .collect();
    Json::Object(vec![
        ("symbol".to_string(), Json::String(export.symbol.clone())),
        (
            "tessName".to_string(),
            Json::String(export.tess_name.clone()),
        ),
        ("params".to_string(), Json::Array(params)),
        ("ret".to_string(), json_ret(&export.ret)),
        (
            "error".to_string(),
            Json::String("tess-status/1".to_string()),
        ),
    ])
}

fn json_ret(ty: &AbiTy) -> Json {
    let (ownership, release) = match ty {
        AbiTy::StrOwned => ("library-owned", Some("tess_abi_string_release")),
        AbiTy::Array(_) => ("library-owned", Some("tess_abi_array_release")),
        AbiTy::Result(ok, _) => match ok.as_ref() {
            AbiTy::StrOwned => ("library-owned", Some("tess_abi_string_release")),
            AbiTy::Array(_) => ("library-owned", Some("tess_abi_array_release")),
            _ => ("value", None),
        },
        _ => ("value", None),
    };
    let mut entries = vec![
        ("type".to_string(), Json::String(tess_type(ty))),
        ("abi".to_string(), Json::String(abi_c_type(ty))),
        ("ownership".to_string(), Json::String(ownership.to_string())),
    ];
    if let Some(release) = release {
        entries.push(("release".to_string(), Json::String(release.to_string())));
    }
    Json::Object(entries)
}

fn target_triple() -> &'static str {
    crate::target::TargetSpec::host_triple()
}

/// Build all M10/M11 artifacts. `abi_version` and package metadata come from
/// the validated manifest.
pub fn generate_artifacts(
    manifest: &Manifest,
    exports: Vec<ExportInfo>,
    structs: Vec<StructLayout>,
) -> AbiArtifacts {
    let package_name = manifest.package_name.clone().unwrap_or_default();
    let package_version = manifest
        .package_version
        .clone()
        .unwrap_or_else(|| "0.0.0".to_string());
    let abi_version = manifest
        .lib
        .as_ref()
        .and_then(|lib| lib.abi_version)
        .unwrap_or(1);

    let mut object = vec![
        ("schema".to_string(), Json::String(SCHEMA.to_string())),
        ("abiVersion".to_string(), Json::Integer(abi_version)),
        (
            "library".to_string(),
            Json::Object(vec![
                ("name".to_string(), Json::String(package_name.clone())),
                ("version".to_string(), Json::String(package_version)),
                (
                    "target".to_string(),
                    Json::String(target_triple().to_string()),
                ),
                ("kind".to_string(), Json::String("cdylib".to_string())),
            ]),
        ),
        (
            "runtime".to_string(),
            Json::Object(vec![
                (
                    "layout".to_string(),
                    Json::String(RUNTIME_LAYOUT.to_string()),
                ),
                (
                    "isolation".to_string(),
                    Json::String("per-library".to_string()),
                ),
            ]),
        ),
        (
            "exports".to_string(),
            Json::Array(exports.iter().map(json_type_export).collect()),
        ),
        (
            "structs".to_string(),
            Json::Array(structs.iter().map(|layout| json_struct(layout)).collect()),
        ),
    ];

    let body = Json::Object(object.clone()).render();
    let hash = format!("fnv1a64:{:016x}", fnv1a64(body.as_bytes()));
    object.push(("hash".to_string(), Json::String(hash.clone())));
    let manifest_json = Json::Object(object).render();

    let abi_header = preamble_header();
    let header = library_header(&package_name, abi_version, &hash, &exports, &structs);
    let export_c = generate_export_c(&package_name, &exports);
    let info_c = generate_info_c(abi_version, &manifest_json);

    AbiArtifacts {
        package_name: package_name.clone(),
        abi_version,
        hash,
        abi_header,
        header_file_name: format!("{package_name}.h"),
        header,
        manifest_file_name: format!("{package_name}.tessabi.json"),
        manifest_json,
        export_c,
        info_c,
        exports,
        structs,
    }
}

fn json_struct(layout: &StructLayout) -> Json {
    Json::Object(vec![
        ("name".to_string(), Json::String(layout.name.clone())),
        ("size".to_string(), Json::Integer(layout.size as i64)),
        ("align".to_string(), Json::Integer(layout.align as i64)),
        (
            "fields".to_string(),
            Json::Array(
                layout
                    .fields
                    .iter()
                    .map(|field| {
                        Json::Object(vec![
                            ("name".to_string(), Json::String(field.name.clone())),
                            ("type".to_string(), Json::String(field.tess_type.clone())),
                            ("abi".to_string(), Json::String(field.abi.clone())),
                            ("offset".to_string(), Json::Integer(field.offset as i64)),
                            ("size".to_string(), Json::Integer(field.size as i64)),
                            ("align".to_string(), Json::Integer(field.align as i64)),
                        ])
                    })
                    .collect(),
            ),
        ),
    ])
}

fn preamble_header() -> String {
    let mut out = String::new();
    out.push_str("#ifndef TESS_ABI_H\n");
    out.push_str("#define TESS_ABI_H\n\n");
    out.push_str("#include <stdint.h>\n");
    out.push_str("#include <stddef.h>\n\n");
    out.push_str("#define TESS_ABI_VERSION 1\n\n");
    out.push_str("typedef int32_t TessStatus;\n");
    out.push_str("enum {\n");
    out.push_str("    TESS_OK           = 0,\n");
    out.push_str("    TESS_ERR_PANIC    = 1,\n");
    out.push_str("    TESS_ERR_INVALID  = 2,\n");
    out.push_str("    TESS_ERR_TESS     = 3,\n");
    out.push_str("    TESS_ERR_INTERNAL = 4\n");
    out.push_str("};\n\n");
    out.push_str("typedef struct TessStrView {\n");
    out.push_str("    const uint8_t *data;\n");
    out.push_str("    int64_t len;\n");
    out.push_str("} TessStrView;\n\n");
    out.push_str("typedef struct TessSliceView {\n");
    out.push_str("    const void *data;\n");
    out.push_str("    int64_t len;\n");
    out.push_str("} TessSliceView;\n\n");
    out.push_str("typedef struct TessString TessString;\n");
    out.push_str("typedef struct TessArray  TessArray;\n\n");
    out.push_str("uint32_t    tess_abi_version(void);\n");
    out.push_str("TessStrView tess_abi_info(void);\n");
    out.push_str("TessStrView tess_abi_last_error(void);\n\n");
    out.push_str("TessStrView tess_abi_string_view(const TessString *s);\n");
    out.push_str("void        tess_abi_string_release(TessString *s);\n");
    out.push_str("TessSliceView tess_abi_array_view(const TessArray *a);\n");
    out.push_str("void        tess_abi_array_release(TessArray *a);\n\n");
    out.push_str("#endif\n");
    out
}

fn library_header(
    package: &str,
    abi_version: i64,
    hash: &str,
    exports: &[ExportInfo],
    structs: &[StructLayout],
) -> String {
    let upper = package.to_ascii_uppercase();
    let mut out = String::new();
    let _ = writeln!(out, "#ifndef TESS_{upper}_H");
    let _ = writeln!(out, "#define TESS_{upper}_H");
    out.push('\n');
    out.push_str("#include \"../tess_abi.h\"\n\n");
    let _ = writeln!(out, "/* abi-version: {abi_version}; hash: {hash} */");
    for layout in structs {
        let _ = writeln!(
            out,
            "typedef struct {upper}_{} {{",
            layout.name.to_ascii_uppercase()
        );
        for field in &layout.fields {
            let _ = writeln!(out, "    {} {};", field.abi, field.name);
        }
        let _ = writeln!(out, "}} {};", layout.name);
        out.push('\n');
    }
    for export in exports {
        let mut params = Vec::new();
        for param in &export.params {
            params.push(format!("{} {}", param.abi, param.name));
        }
        let out_name = out_param_name(&export.ret);
        if let Some(out_name) = out_name {
            params.push(format!("{} *{out_name}", out_abi_type(&export.ret)));
        }
        let _ = writeln!(out, "TessStatus {}({});", export.symbol, params.join(", "));
    }
    out.push('\n');
    let _ = writeln!(out, "#endif");
    out
}

fn out_abi_type(ret: &AbiTy) -> String {
    match ret {
        AbiTy::Unit => "void".to_string(),
        AbiTy::Result(ok, _) => abi_c_type(ok),
        other => abi_c_type(other),
    }
}

fn out_param_name(ret: &AbiTy) -> Option<&'static str> {
    match ret {
        AbiTy::Unit => None,
        AbiTy::Result(ok, _) if matches!(ok.as_ref(), AbiTy::Unit) => None,
        _ => Some("out_ret"),
    }
}

// ---------------------------------------------------------------------------
// M11: generated C wrappers and per-library constants
// ---------------------------------------------------------------------------

fn internal_ret_type(ret: &AbiTy) -> String {
    match ret {
        AbiTy::Unit => "void".to_string(),
        AbiTy::Result(_, _) => "void *".to_string(),
        other => internal_c_type(other),
    }
}

fn c_escape(text: &str) -> String {
    // Re-use the JSON escaper (valid for C basic strings) and keep UTF-8.
    json::escape(text)
}

pub fn generate_export_c(package: &str, exports: &[ExportInfo]) -> String {
    let mut out = String::new();
    out.push_str("/* Generated by the Tess compiler (v0.3 M11); do not edit. */\n");
    out.push_str("#include <stdint.h>\n");
    out.push_str("#include <stddef.h>\n");
    out.push_str("#include <setjmp.h>\n\n");
    out.push_str("typedef int32_t TessStatus;\n");
    out.push_str("typedef struct TessString TessString;\n");
    out.push_str("typedef struct TessArray TessArray;\n");
    out.push_str("typedef struct TessStrView { const uint8_t *data; int64_t len; } TessStrView;\n");
    out.push_str(
        "typedef struct TessSliceView { const void *data; int64_t len; } TessSliceView;\n",
    );
    out.push_str("typedef struct TessError { int64_t code; TessString *message; } TessError;\n\n");
    out.push_str("#if defined(_WIN32)\n");
    out.push_str("#define TESS_EXPORT __declspec(dllexport)\n");
    out.push_str("#else\n");
    out.push_str("#define TESS_EXPORT __attribute__((visibility(\"default\")))\n");
    out.push_str("#endif\n\n");
    out.push_str("extern TessString *tess_str_new(const char *, int64_t);\n");
    out.push_str("extern void tess_str_release(TessString *);\n");
    out.push_str(
        "extern TessArray *tess_array_from_view(const void *, int64_t, int64_t, int32_t);\n",
    );
    out.push_str("extern void tess_array_release(TessArray *);\n");
    out.push_str("extern jmp_buf *tess_ffi_jmp_buffer(void);\n");
    out.push_str("extern void tess_ffi_guard_arm(void);\n");
    out.push_str("extern void tess_ffi_guard_disarm(void);\n");
    out.push_str("extern void tess_ffi_set_error(int32_t, const char *, int64_t);\n");
    out.push_str("extern void tess_ffi_set_error_from_handle(int32_t, TessString *);\n");
    out.push_str("extern void tess_ffi_set_invalid(const char *);\n\n");
    for export in exports {
        for param in &export.params {
            if let AbiTy::StructRef { name, .. } = &param.ty {
                let _ = writeln!(out, "typedef struct {name} {name};");
            }
        }
    }
    out.push('\n');

    for export in exports {
        // Internal declaration (Tess ABI).
        let mut params = Vec::new();
        for param in &export.params {
            params.push(internal_c_type(&param.ty));
        }
        let ret = internal_ret_type(&export.ret);
        let _ = writeln!(
            out,
            "extern {ret} tess_fn_{}({});",
            export.tess_name,
            params.join(", ")
        );
    }
    out.push('\n');

    for export in exports {
        let mut params = Vec::new();
        for param in &export.params {
            params.push(format!("{} {}", abi_c_type(&param.ty), param.name));
        }
        if let Some(out_name) = out_param_name(&export.ret) {
            params.push(format!("{} *{out_name}", out_abi_type(&export.ret)));
        }
        let _ = writeln!(
            out,
            "TESS_EXPORT TessStatus {}({}) {{",
            export.symbol,
            params.join(", ")
        );
        out.push_str("    if (setjmp(*tess_ffi_jmp_buffer()) != 0) {\n");
        out.push_str("        return 1;\n");
        out.push_str("    }\n");

        // Parameter decoding.
        let mut call_args = Vec::new();
        let mut releases = Vec::new();
        for param in &export.params {
            match &param.ty {
                AbiTy::Bool => {
                    let _ = writeln!(out, "    if ({} > 1) {{ tess_ffi_set_invalid(\"Bool parameter must be 0 or 1\"); return 2; }}", param.name);
                    call_args.push(format!("({} != 0)", param.name));
                }
                AbiTy::Char => {
                    let _ = writeln!(out, "    if ({} > 0x10FFFFu) {{ tess_ffi_set_invalid(\"Char parameter is not a Unicode scalar\"); return 2; }}", param.name);
                    call_args.push(param.name.clone());
                }
                AbiTy::Int(_) | AbiTy::Float(_) => call_args.push(param.name.clone()),
                AbiTy::StrRef => {
                    let _ = writeln!(out, "    if ({}.len < 0) {{ tess_ffi_set_invalid(\"string view length must be non-negative\"); return 2; }}", param.name);
                    let copy = format!("{}_copy", param.name);
                    let _ = writeln!(
                        out,
                        "    TessString *{copy} = tess_str_new((const char *){}.data, {}.len);",
                        param.name, param.name
                    );
                    releases.push(format!("tess_str_release({copy});"));
                    call_args.push(format!("&{copy}"));
                }
                AbiTy::Slice(elem) => {
                    let (elem_size, is_string) = slice_elem(&elem);
                    let _ = writeln!(out, "    if ({}.len < 0) {{ tess_ffi_set_invalid(\"slice length must be non-negative\"); return 2; }}", param.name);
                    let copy = format!("{}_copy", param.name);
                    let _ = writeln!(
                        out,
                        "    TessArray *{copy} = tess_array_from_view({}.data, {}.len, {elem_size}, {is_string});",
                        param.name, param.name
                    );
                    releases.push(format!("tess_array_release({copy});"));
                    call_args.push(copy);
                }
                AbiTy::StructRef { name, .. } => {
                    call_args.push(format!("({name} *)(void *){}", param.name));
                }
                AbiTy::StrOwned
                | AbiTy::Array(_)
                | AbiTy::Result(_, _)
                | AbiTy::Unit
                | AbiTy::Error => {
                    // Not reachable for parameters (validated earlier).
                    call_args.push(param.name.clone());
                }
            }
        }

        out.push_str("    tess_ffi_guard_arm();\n");
        let call = format!("tess_fn_{}({})", export.tess_name, call_args.join(", "));
        match &export.ret {
            AbiTy::Unit => {
                let _ = writeln!(out, "    {call};");
                out.push_str("    tess_ffi_guard_disarm();\n");
                emit_releases(&mut out, &releases);
                out.push_str("    return 0;\n");
            }
            AbiTy::Result(ok, _) => {
                let _ = writeln!(out, "    void *raw = {call};");
                out.push_str("    int64_t tag = *(int64_t *)raw;\n");
                out.push_str("    if (tag != 0) {\n");
                out.push_str(
                    "        TessError *error = (TessError *)(*(void **)((char *)raw + 8));\n",
                );
                out.push_str("        if (error != 0) {\n");
                out.push_str("            tess_ffi_set_error_from_handle((int32_t)error->code, error->message);\n");
                out.push_str("        }\n");
                out.push_str("        tess_ffi_guard_disarm();\n");
                emit_releases(&mut out, &releases);
                out.push_str("        return 3;\n");
                out.push_str("    }\n");
                if let Some(out_name) = out_param_name(&export.ret) {
                    let _ = writeln!(out, "    *{out_name} = {};", payload_value(ok, "raw"));
                }
                out.push_str("    tess_ffi_guard_disarm();\n");
                emit_releases(&mut out, &releases);
                out.push_str("    return 0;\n");
            }
            other => {
                let value = format!("{call}");
                if let Some(out_name) = out_param_name(&export.ret) {
                    let _ = writeln!(out, "    *{out_name} = {value};");
                } else {
                    let _ = writeln!(out, "    (void){value};");
                }
                out.push_str("    tess_ffi_guard_disarm();\n");
                emit_releases(&mut out, &releases);
                out.push_str("    return 0;\n");
                let _ = other;
            }
        }
        out.push_str("}\n\n");
    }

    // Touch the package name so the generated file records its origin.
    let _ = writeln!(out, "/* library: {package}; exports: {} */", exports.len());
    out
}

fn emit_releases(out: &mut String, releases: &[String]) {
    for release in releases {
        let _ = writeln!(out, "    {release}");
    }
}

pub(crate) fn slice_elem(ty: &AbiTy) -> (u64, i32) {
    match ty {
        AbiTy::Bool => (1, 0),
        AbiTy::Char => (4, 0),
        AbiTy::Int(int) => ((int_bits(*int) / 8) as u64, 0),
        AbiTy::Float(FloatTy::F32) => (4, 0),
        AbiTy::Float(FloatTy::F64) => (8, 0),
        AbiTy::StrRef | AbiTy::StrOwned => (8, 1),
        _ => (8, 0),
    }
}

fn payload_value(ok: &AbiTy, raw: &str) -> String {
    match ok {
        AbiTy::Unit => "0".to_string(),
        AbiTy::Bool => format!("(*(_Bool *)((char *){raw} + 8))"),
        AbiTy::Char => format!("(*(uint32_t *)((char *){raw} + 8))"),
        AbiTy::Int(IntTy::I8) => format!("(*(int8_t *)((char *){raw} + 8))"),
        AbiTy::Int(IntTy::I16) => format!("(*(int16_t *)((char *){raw} + 8))"),
        AbiTy::Int(IntTy::I32) => format!("(*(int32_t *)((char *){raw} + 8))"),
        AbiTy::Int(IntTy::I64) => format!("(*(int64_t *)((char *){raw} + 8))"),
        AbiTy::Int(IntTy::U8) => format!("(*(uint8_t *)((char *){raw} + 8))"),
        AbiTy::Int(IntTy::U16) => format!("(*(uint16_t *)((char *){raw} + 8))"),
        AbiTy::Int(IntTy::U32) => format!("(*(uint32_t *)((char *){raw} + 8))"),
        AbiTy::Int(IntTy::U64) => format!("(*(uint64_t *)((char *){raw} + 8))"),
        AbiTy::Float(FloatTy::F32) => format!("(*(float *)((char *){raw} + 8))"),
        AbiTy::Float(FloatTy::F64) => format!("(*(double *)((char *){raw} + 8))"),
        AbiTy::StrOwned => format!("(*(TessString **)((char *){raw} + 8))"),
        AbiTy::Array(_) => format!("(*(TessArray **)((char *){raw} + 8))"),
        AbiTy::StructRef { .. } => format!("(*(void **)((char *){raw} + 8))"),
        AbiTy::StrRef | AbiTy::Slice(_) | AbiTy::Result(_, _) | AbiTy::Error => "0".to_string(),
    }
}

fn generate_info_c(abi_version: i64, manifest_json: &str) -> String {
    let mut out = String::new();
    out.push_str("/* Generated by the Tess compiler (v0.3 M10); do not edit. */\n");
    out.push_str("#include <stdint.h>\n");
    out.push_str("#include <stddef.h>\n\n");
    out.push_str(
        "typedef struct TessStrView { const uint8_t *data; int64_t len; } TessStrView;\n\n",
    );
    out.push_str("#if defined(_WIN32)\n");
    out.push_str("#define TESS_EXPORT __declspec(dllexport)\n");
    out.push_str("#else\n");
    out.push_str("#define TESS_EXPORT __attribute__((visibility(\"default\")))\n");
    out.push_str("#endif\n\n");
    let _ = writeln!(
        out,
        "static const char TESS_ABI_INFO_JSON[] = \"{}\";",
        c_escape(manifest_json)
    );
    out.push_str("\n");
    let _ = writeln!(
        out,
        "TESS_EXPORT uint32_t tess_abi_version(void) {{ return {abi_version}u; }}"
    );
    out.push_str("TESS_EXPORT TessStrView tess_abi_info(void) {\n");
    out.push_str("    TessStrView view;\n");
    out.push_str("    view.data = (const uint8_t *)TESS_ABI_INFO_JSON;\n");
    out.push_str("    view.len = (int64_t)(sizeof(TESS_ABI_INFO_JSON) - 1);\n");
    out.push_str("    return view;\n");
    out.push_str("}\n");
    out
}

// ---------------------------------------------------------------------------
// `abi verify` / `abi diff`
// ---------------------------------------------------------------------------

struct JsonParser<'a> {
    chars: Vec<char>,
    index: usize,
    _source: &'a str,
}

impl<'a> JsonParser<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            chars: source.chars().collect(),
            index: 0,
            _source: source,
        }
    }

    fn skip(&mut self) {
        while self.index < self.chars.len()
            && matches!(self.chars[self.index], ' ' | '\t' | '\r' | '\n')
        {
            self.index += 1;
        }
    }

    fn parse(&mut self) -> Result<Json, String> {
        self.skip();
        let value = self.value()?;
        self.skip();
        if self.index != self.chars.len() {
            return Err("trailing characters after JSON value".to_string());
        }
        Ok(value)
    }

    fn value(&mut self) -> Result<Json, String> {
        self.skip();
        let Some(ch) = self.chars.get(self.index).copied() else {
            return Err("unexpected end of JSON".to_string());
        };
        match ch {
            '{' => self.object(),
            '[' => self.array(),
            '"' => Ok(Json::String(self.string()?)),
            't' => self.keyword("true", Json::Bool(true)),
            'f' => self.keyword("false", Json::Bool(false)),
            'n' => self.keyword("null", Json::Null),
            '-' | '0'..='9' => self.number(),
            _ => Err(format!("unexpected character `{ch}` in JSON")),
        }
    }

    fn keyword(&mut self, word: &str, value: Json) -> Result<Json, String> {
        if self.chars[self.index..].starts_with(&word.chars().collect::<Vec<_>>()) {
            self.index += word.len();
            Ok(value)
        } else {
            Err(format!("expected `{word}`"))
        }
    }

    fn string(&mut self) -> Result<String, String> {
        if self.chars.get(self.index) != Some(&'"') {
            return Err("expected string".to_string());
        }
        self.index += 1;
        let mut out = String::new();
        while let Some(ch) = self.chars.get(self.index).copied() {
            self.index += 1;
            match ch {
                '"' => return Ok(out),
                '\\' => {
                    let Some(escape) = self.chars.get(self.index).copied() else {
                        return Err("unterminated escape".to_string());
                    };
                    self.index += 1;
                    match escape {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'b' => out.push('\u{08}'),
                        'f' => out.push('\u{0C}'),
                        'u' => {
                            let mut code = 0u32;
                            for _ in 0..4 {
                                let Some(hex) = self.chars.get(self.index).copied() else {
                                    return Err("unterminated \\u escape".to_string());
                                };
                                self.index += 1;
                                code = code * 16
                                    + hex
                                        .to_digit(16)
                                        .ok_or_else(|| "invalid \\u escape".to_string())?;
                            }
                            out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                        }
                        other => return Err(format!("invalid escape `\\{other}`")),
                    }
                }
                other => out.push(other),
            }
        }
        Err("unterminated string".to_string())
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.index;
        if self.chars[self.index] == '-' {
            self.index += 1;
        }
        while self.index < self.chars.len() && self.chars[self.index].is_ascii_digit() {
            self.index += 1;
        }
        let text: String = self.chars[start..self.index].iter().collect();
        text.parse::<i64>()
            .map(Json::Integer)
            .map_err(|_| format!("invalid integer `{text}` (only integers are supported)"))
    }

    fn array(&mut self) -> Result<Json, String> {
        self.index += 1;
        let mut values = Vec::new();
        self.skip();
        if self.chars.get(self.index) == Some(&']') {
            self.index += 1;
            return Ok(Json::Array(values));
        }
        loop {
            values.push(self.value()?);
            self.skip();
            match self.chars.get(self.index) {
                Some(',') => {
                    self.index += 1;
                }
                Some(']') => {
                    self.index += 1;
                    return Ok(Json::Array(values));
                }
                _ => return Err("expected `,` or `]` in JSON array".to_string()),
            }
        }
    }

    fn object(&mut self) -> Result<Json, String> {
        self.index += 1;
        let mut entries = Vec::new();
        self.skip();
        if self.chars.get(self.index) == Some(&'}') {
            self.index += 1;
            return Ok(Json::Object(entries));
        }
        loop {
            self.skip();
            let key = self.string()?;
            self.skip();
            if self.chars.get(self.index) != Some(&':') {
                return Err("expected `:` in JSON object".to_string());
            }
            self.index += 1;
            let value = self.value()?;
            entries.push((key, value));
            self.skip();
            match self.chars.get(self.index) {
                Some(',') => {
                    self.index += 1;
                }
                Some('}') => {
                    self.index += 1;
                    return Ok(Json::Object(entries));
                }
                _ => return Err("expected `,` or `}` in JSON object".to_string()),
            }
        }
    }
}

#[derive(Debug)]
pub struct VerifyOutcome {
    pub ok: bool,
    pub message: String,
}

pub fn verify_manifest_json(source: &str) -> VerifyOutcome {
    let mut parser = JsonParser::new(source);
    let json = match parser.parse() {
        Ok(json) => json,
        Err(message) => {
            return VerifyOutcome {
                ok: false,
                message: format!("invalid JSON: {message}"),
            }
        }
    };
    let Some(schema) = json.get("schema").and_then(Json::as_str) else {
        return VerifyOutcome {
            ok: false,
            message: "missing `schema`".to_string(),
        };
    };
    if schema != SCHEMA {
        return VerifyOutcome {
            ok: false,
            message: format!("schema mismatch: expected `{SCHEMA}`, found `{schema}`"),
        };
    }
    let Some(runtime_layout) = json
        .get("runtime")
        .and_then(|runtime| runtime.get("layout"))
        .and_then(Json::as_str)
    else {
        return VerifyOutcome {
            ok: false,
            message: "missing `runtime.layout`".to_string(),
        };
    };
    if runtime_layout != RUNTIME_LAYOUT {
        return VerifyOutcome {
            ok: false,
            message: format!(
                "runtime layout mismatch: expected `{RUNTIME_LAYOUT}`, found `{runtime_layout}`"
            ),
        };
    }
    let Some(abi_version) = json.get("abiVersion").and_then(Json::as_i64) else {
        return VerifyOutcome {
            ok: false,
            message: "missing `abiVersion`".to_string(),
        };
    };
    if abi_version <= 0 {
        return VerifyOutcome {
            ok: false,
            message: "`abiVersion` must be positive".to_string(),
        };
    }
    let Some(recorded_hash) = json.get("hash").and_then(Json::as_str) else {
        return VerifyOutcome {
            ok: false,
            message: "missing `hash`".to_string(),
        };
    };
    let Some(Json::Object(entries)) = Some(&json) else {
        unreachable!()
    };
    let body_entries: Vec<(String, Json)> = entries
        .iter()
        .filter(|(key, _)| key != "hash")
        .cloned()
        .collect();
    let body = Json::Object(body_entries).render();
    let computed = format!("fnv1a64:{:016x}", fnv1a64(body.as_bytes()));
    if computed != recorded_hash {
        return VerifyOutcome {
            ok: false,
            message: format!("hash mismatch: recorded `{recorded_hash}`, computed `{computed}`"),
        };
    }
    VerifyOutcome {
        ok: true,
        message: format!("ok: schema={SCHEMA} abiVersion={abi_version} hash={recorded_hash}"),
    }
}

/// Result of cross-checking a parsed manifest against a shared-library image
/// (v0.5 M22I/M22N).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryVerifyOutcome {
    pub ok: bool,
    pub message: String,
}

const STT_FUNC: u8 = 2;
const ABI_MANIFEST_MARKERS: [&[u8]; 2] =
    [b"\"schema\": \"tess-abi/1\"", b"\"schema\":\"tess-abi/1\""];

/// One section of a shared library, format-neutral for ABI verification.
#[derive(Debug, Clone)]
pub struct LibrarySection {
    pub name: String,
    pub data: Vec<u8>,
}

/// One exported symbol of a shared library.
#[derive(Debug, Clone)]
pub struct LibraryExport {
    pub name: String,
    pub function: bool,
}

/// Format-neutral read-only view of an ELF shared object or a Windows PE DLL
/// (v0.5 M22N). Both `abi verify` readers adapt to this view so the contract
/// checks stay identical across object formats.
#[derive(Debug, Clone)]
pub struct LibraryImage {
    pub sections: Vec<LibrarySection>,
    pub exports: Vec<LibraryExport>,
}

impl LibraryImage {
    /// Adapt an ELF `ET_DYN` image (`M22I`).
    pub fn from_elf(image: &DynamicImage) -> Self {
        Self {
            sections: image
                .sections
                .iter()
                .map(|section| LibrarySection {
                    name: section.name.clone(),
                    data: section.data.clone(),
                })
                .collect(),
            exports: image
                .exports
                .iter()
                .map(|export| LibraryExport {
                    name: export.name.clone(),
                    function: export.kind == STT_FUNC,
                })
                .collect(),
        }
    }

    /// Adapt a PE32+ DLL image (`M22N`).
    pub fn from_pe(image: &PeImage) -> Self {
        Self {
            sections: image
                .sections()
                .iter()
                .map(|section| LibrarySection {
                    name: section.name.clone(),
                    data: section.data.clone(),
                })
                .collect(),
            exports: image
                .exports()
                .iter()
                .map(|export| LibraryExport {
                    name: export.name.clone(),
                    function: export.function,
                })
                .collect(),
        }
    }

    /// Look up a section by name.
    pub fn section(&self, name: &str) -> Option<&LibrarySection> {
        self.sections.iter().find(|section| section.name == name)
    }

    /// Look up an exported symbol by name.
    pub fn export(&self, name: &str) -> Option<&LibraryExport> {
        self.exports.iter().find(|export| export.name == name)
    }
}

/// Statically cross-check a `.tessabi.json` contract against an ELF shared
/// object read by [`crate::obj::elf::read_dynamic`]. The image is never
/// executed and no C compiler is involved.
pub fn verify_contract_in_image(contract: &Contract, image: &DynamicImage) -> LibraryVerifyOutcome {
    verify_contract_in_library(contract, &LibraryImage::from_elf(image))
}

/// Statically cross-check a `.tessabi.json` contract against a PE32+ DLL read
/// by [`crate::obj::pe::read_dynamic`] (v0.5 M22N). The image is never loaded
/// and no C compiler is involved.
pub fn verify_contract_in_pe_image(contract: &Contract, image: &PeImage) -> LibraryVerifyOutcome {
    verify_contract_in_library(contract, &LibraryImage::from_pe(image))
}

/// Format-neutral contract check shared by the ELF and PE readers.
pub fn verify_contract_in_library(
    contract: &Contract,
    image: &LibraryImage,
) -> LibraryVerifyOutcome {
    let required = ["tess_abi_version", "tess_abi_info"];
    if required
        .iter()
        .any(|name| image.export(name).map(|export| export.function) != Some(true))
    {
        return LibraryVerifyOutcome {
            ok: false,
            message: "library does not export tess_abi_version/tess_abi_info".to_string(),
        };
    }

    let Some(embedded_text) = find_embedded_manifest(image) else {
        return LibraryVerifyOutcome {
            ok: false,
            message: "library does not embed an ABI manifest".to_string(),
        };
    };
    let embedded = match parse_contract_json(&embedded_text) {
        Ok(embedded) => embedded,
        Err(message) => {
            return LibraryVerifyOutcome {
                ok: false,
                message: format!("library ABI manifest is invalid: {message}"),
            }
        }
    };

    if embedded.abi_version != contract.abi_version {
        return LibraryVerifyOutcome {
            ok: false,
            message: format!(
                "ABI version mismatch: manifest {}, library {}",
                contract.abi_version, embedded.abi_version
            ),
        };
    }
    if embedded.hash != contract.hash {
        return LibraryVerifyOutcome {
            ok: false,
            message: "library ABI info does not match the manifest".to_string(),
        };
    }
    for export in &contract.exports {
        if image.export(&export.symbol).is_none() {
            return LibraryVerifyOutcome {
                ok: false,
                message: format!("library does not export `{}`", export.symbol),
            };
        }
    }

    let expected: std::collections::BTreeSet<&str> = contract
        .exports
        .iter()
        .map(|export| export.symbol.as_str())
        .collect();
    let found: std::collections::BTreeSet<&str> = embedded
        .exports
        .iter()
        .map(|export| export.symbol.as_str())
        .collect();
    if expected != found {
        return LibraryVerifyOutcome {
            ok: false,
            message: "library ABI manifest exports do not match the manifest".to_string(),
        };
    }

    LibraryVerifyOutcome {
        ok: true,
        message: format!(
            "ok: library abiVersion={} hash={} exports={}",
            contract.abi_version,
            contract.hash,
            contract.exports.len()
        ),
    }
}

/// Locate the ABI manifest JSON embedded in a shared object. `.rodata`
/// (ELF), `.rdata` (PE) and `.data` are searched first; a marker plus brace
/// matching avoids depending on the exact indentation written by
/// [`Json::render`].
fn find_embedded_manifest(image: &LibraryImage) -> Option<String> {
    const PREFERRED: [&str; 3] = [".rodata", ".rdata", ".data"];
    let mut ordered: Vec<&LibrarySection> = Vec::new();
    for name in PREFERRED {
        if let Some(section) = image.section(name) {
            ordered.push(section);
        }
    }
    for section in &image.sections {
        if !PREFERRED.contains(&section.name.as_str()) {
            ordered.push(section);
        }
    }
    ordered
        .into_iter()
        .find_map(|section| extract_manifest_object(&section.data))
}

fn extract_manifest_object(data: &[u8]) -> Option<String> {
    let position = ABI_MANIFEST_MARKERS
        .iter()
        .find_map(|marker| find_subslice(data, marker))?;
    let start = data[..position].iter().rposition(|byte| *byte == b'{')?;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, byte) in data[start..].iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    let end = start + offset + 1;
                    return String::from_utf8(data[start..end].to_vec()).ok();
                }
            }
            _ => {}
        }
    }
    None
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[derive(Debug, Default)]
pub struct DiffOutcome {
    pub differences: Vec<String>,
}

pub fn diff_manifests(a: &str, b: &str) -> Result<DiffOutcome, String> {
    let left = JsonParser::new(a).parse()?;
    let right = JsonParser::new(b).parse()?;
    let mut outcome = DiffOutcome::default();

    let left_exports = export_map(&left);
    let right_exports = export_map(&right);
    for (name, left_entry) in &left_exports {
        match right_exports.get(name) {
            None => outcome.differences.push(format!("removed export `{name}`")),
            Some(right_entry) if right_entry != left_entry => {
                outcome.differences.push(format!("changed export `{name}`"));
            }
            _ => {}
        }
    }
    for name in right_exports.keys() {
        if !left_exports.contains_key(name) {
            outcome.differences.push(format!("added export `{name}`"));
        }
    }

    let left_structs = struct_map(&left);
    let right_structs = struct_map(&right);
    for (name, left_entry) in &left_structs {
        match right_structs.get(name) {
            None => outcome.differences.push(format!("removed struct `{name}`")),
            Some(right_entry) if right_entry != left_entry => {
                outcome.differences.push(format!("changed struct `{name}`"));
            }
            _ => {}
        }
    }
    for name in right_structs.keys() {
        if !left_structs.contains_key(name) {
            outcome.differences.push(format!("added struct `{name}`"));
        }
    }
    Ok(outcome)
}

fn export_map(json: &Json) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if let Some(exports) = json.get("exports").and_then(Json::as_array) {
        for export in exports {
            if let (Some(name), Some(symbol)) = (
                export.get("tessName").and_then(Json::as_str),
                export.get("symbol").and_then(Json::as_str),
            ) {
                map.insert(name.to_string(), symbol.to_string());
            }
        }
    }
    map
}

fn struct_map(json: &Json) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if let Some(structs) = json.get("structs").and_then(Json::as_array) {
        for item in structs {
            if let Some(name) = item.get("name").and_then(Json::as_str) {
                map.insert(name.to_string(), item.render());
            }
        }
    }
    map
}

// ---------------------------------------------------------------------------
// Helpers used by the CLI / codegen
// ---------------------------------------------------------------------------

/// Locate the root source path relative to the manifest's directory.
pub fn root_path(manifest_dir: &std::path::Path, lib: &LibSection) -> Option<std::path::PathBuf> {
    let root = lib.root.as_ref()?;
    let path = manifest_dir.join(root);
    if path.is_file() {
        Some(path)
    } else {
        None
    }
}

/// True when a type needs a struct layout entry.
pub fn type_references_struct(ty: &AbiTy) -> Option<&str> {
    match ty {
        AbiTy::StructRef { name, .. } => Some(name),
        AbiTy::Result(ok, _) => type_references_struct(ok),
        _ => None,
    }
}

/// Render a `Ty` from the checker for comparison in tests.
pub fn ty_display(ty: &Ty) -> String {
    ty.to_string()
}

// ---------------------------------------------------------------------------
// M12: plugin ABI contract (`.tessabi.json`) parsing
// ---------------------------------------------------------------------------

/// A plugin contract reconstructed from a `.tessabi.json` file.
#[derive(Debug, Clone)]
pub struct Contract {
    pub abi_version: i64,
    pub schema: String,
    pub runtime_layout: String,
    pub hash: String,
    pub library_name: String,
    pub target: String,
    pub exports: Vec<ExportInfo>,
}

/// Parse a `.tessabi.json` document. `source` is the raw file text; the
/// returned error is suitable for E9005 diagnostics.
pub fn parse_contract_json(source: &str) -> Result<Contract, String> {
    let json = JsonParser::new(source)
        .parse()
        .map_err(|message| format!("invalid JSON: {message}"))?;
    let schema = json
        .get("schema")
        .and_then(Json::as_str)
        .ok_or_else(|| "missing `schema`".to_string())?;
    if schema != SCHEMA {
        return Err(format!(
            "schema mismatch: expected `{SCHEMA}`, found `{schema}`"
        ));
    }
    let abi_version = json
        .get("abiVersion")
        .and_then(Json::as_i64)
        .ok_or_else(|| "missing `abiVersion`".to_string())?;
    if abi_version <= 0 {
        return Err("`abiVersion` must be positive".to_string());
    }
    let runtime_layout = json
        .get("runtime")
        .and_then(|runtime| runtime.get("layout"))
        .and_then(Json::as_str)
        .ok_or_else(|| "missing `runtime.layout`".to_string())?;
    if runtime_layout != RUNTIME_LAYOUT {
        return Err(format!(
            "runtime layout mismatch: expected `{RUNTIME_LAYOUT}`, found `{runtime_layout}`"
        ));
    }
    let hash = json
        .get("hash")
        .and_then(Json::as_str)
        .ok_or_else(|| "missing `hash`".to_string())?
        .to_string();
    let library = json.get("library");
    let library_name = library
        .and_then(|item| item.get("name"))
        .and_then(Json::as_str)
        .unwrap_or("")
        .to_string();
    let target = library
        .and_then(|item| item.get("target"))
        .and_then(Json::as_str)
        .unwrap_or("")
        .to_string();

    let mut exports = Vec::new();
    if let Some(items) = json.get("exports").and_then(Json::as_array) {
        for item in items {
            let symbol = item
                .get("symbol")
                .and_then(Json::as_str)
                .ok_or_else(|| "export is missing `symbol`".to_string())?;
            let tess_name = item
                .get("tessName")
                .and_then(Json::as_str)
                .ok_or_else(|| "export is missing `tessName`".to_string())?;
            let mut params = Vec::new();
            if let Some(list) = item.get("params").and_then(Json::as_array) {
                for param in list {
                    let name = param.get("name").and_then(Json::as_str).ok_or_else(|| {
                        format!("export `{tess_name}` parameter is missing `name`")
                    })?;
                    let text = param.get("type").and_then(Json::as_str).ok_or_else(|| {
                        format!("export `{tess_name}` parameter `{name}` is missing `type`")
                    })?;
                    let ty = parse_abi_type(text).ok_or_else(|| {
                        format!(
                            "export `{tess_name}` parameter `{name}` has unsupported type `{text}`"
                        )
                    })?;
                    check_param_ty(&ty).map_err(|message| {
                        format!(
                            "export `{tess_name}` parameter `{name}` is not FFI-safe: {message}"
                        )
                    })?;
                    params.push(ParamInfo {
                        name: name.to_string(),
                        tess_type: text.to_string(),
                        abi: abi_c_type(&ty),
                        ty,
                    });
                }
            }
            let ret = item
                .get("ret")
                .and_then(|ret| ret.get("type"))
                .and_then(Json::as_str)
                .ok_or_else(|| format!("export `{tess_name}` is missing `ret.type`"))?;
            let ret = parse_abi_type(ret).ok_or_else(|| {
                format!("export `{tess_name}` has unsupported return type `{ret}`")
            })?;
            check_ret_ty(&ret).map_err(|message| {
                format!("export `{tess_name}` return type is not FFI-safe: {message}")
            })?;
            exports.push(ExportInfo {
                symbol: symbol.to_string(),
                tess_name: tess_name.to_string(),
                params,
                ret,
            });
        }
    }
    exports.sort_by(|left, right| left.tess_name.cmp(&right.tess_name));
    Ok(Contract {
        abi_version,
        schema: schema.to_string(),
        runtime_layout: runtime_layout.to_string(),
        hash,
        library_name,
        target,
        exports,
    })
}

/// Parse a Tess type name from `.tessabi.json` into an [`AbiTy`].
pub fn parse_abi_type(text: &str) -> Option<AbiTy> {
    let text = text.trim();
    if text == "Unit" {
        return Some(AbiTy::Unit);
    }
    if text == "Bool" {
        return Some(AbiTy::Bool);
    }
    if text == "Char" {
        return Some(AbiTy::Char);
    }
    if text == "String" {
        return Some(AbiTy::StrOwned);
    }
    if text == "Error" {
        return Some(AbiTy::Error);
    }
    if text == "&String" {
        return Some(AbiTy::StrRef);
    }
    if let Some(inner) = text.strip_prefix("&var ") {
        return Some(AbiTy::StructRef {
            name: inner.trim().to_string(),
            mutable: true,
        });
    }
    if let Some(inner) = text.strip_prefix('&') {
        if let Some(elem) = inner
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            return Some(AbiTy::Slice(Box::new(parse_abi_type(elem)?)));
        }
        return Some(AbiTy::StructRef {
            name: inner.trim().to_string(),
            mutable: false,
        });
    }
    if let Some(elem) = text
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        return Some(AbiTy::Array(Box::new(parse_abi_type(elem)?)));
    }
    if let Some(rest) = text.strip_prefix("Result<") {
        let rest = rest.strip_suffix('>')?;
        let (ok, err) = split_top_level(rest, ',')?;
        return Some(AbiTy::Result(
            Box::new(parse_abi_type(ok)?),
            Box::new(parse_abi_type(err)?),
        ));
    }
    if let Some(int) = IntTy::from_name(text) {
        return Some(AbiTy::Int(int));
    }
    match text {
        "Float32" => Some(AbiTy::Float(FloatTy::F32)),
        "Float64" => Some(AbiTy::Float(FloatTy::F64)),
        _ => None,
    }
}

fn split_top_level(text: &str, separator: char) -> Option<(&str, &str)> {
    let mut depth = 0i32;
    for (index, ch) in text.char_indices() {
        match ch {
            '<' | '[' => depth += 1,
            '>' | ']' => depth -= 1,
            _ if ch == separator && depth == 0 => {
                return Some((&text[..index], &text[index + separator.len_utf8()..]));
            }
            _ => {}
        }
    }
    None
}
