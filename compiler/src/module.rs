//! v0.4 module graph (M13–M15, M17).
//!
//! A program is a graph of `.tess` files. The root file is given on the
//! command line; `import "relative/path.tess" as alias;` edges are loaded
//! depth-first in source order. Every file is parsed with a disjoint offset
//! base so the expression type table (keyed by offsets) never confuses two
//! modules.
//!
//! After loading, the graph is *lowered* into a single `Program`: names in
//! non-root modules are rewritten to canonical module-keyed names
//! (`math::Point`, `math::add`), imported aliases are resolved, `pub`
//! visibility is enforced, and imported `test` blocks are dropped. The
//! existing checker and code generator then run unchanged. Diagnostics are
//! mapped back to their owning file by offset.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path as FsPath, PathBuf};

use crate::ast::*;
use crate::diagnostic::Diagnostic;
use crate::lexer;
use crate::parser;
use crate::span::Span;

pub type ModuleId = u32;

/// Built-in standard library modules registered by the checker. This is the
/// single source of truth shared by the loader and the checker.
pub const BUILTIN_STD_MODULES: &[&str] = &[
    "cli", "fs", "io", "process", "path", "string", "vec", "map", "dynlib", "json",
];

pub fn is_builtin_std(name: &str) -> bool {
    BUILTIN_STD_MODULES.contains(&name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StdlibRootSource {
    Cli,
    Env,
    #[default]
    None,
}

#[derive(Debug, Clone, Default)]
pub struct StdlibRoots {
    pub dirs: Vec<PathBuf>,
    pub source: StdlibRootSource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StdlibResolution {
    Builtin,
    File(PathBuf),
    Missing,
    Ambiguous(Vec<PathBuf>),
}

#[derive(Debug, Clone)]
pub struct ModuleDiagnostic {
    pub unit: ModuleId,
    pub diagnostic: Diagnostic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleOrigin {
    Root,
    File,
    Stdlib,
}

#[derive(Debug, Clone)]
pub enum ImportTarget {
    Builtin(String),
    Module(ModuleId),
}

#[derive(Debug, Clone)]
pub struct ResolvedImport {
    pub alias: String,
    pub target: ImportTarget,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct ModuleUnit {
    pub id: ModuleId,
    pub identity: String,
    pub physical: PathBuf,
    pub display: String,
    pub key: String,
    pub source: String,
    pub program: Program,
    pub origin: ModuleOrigin,
    pub imports: Vec<ResolvedImport>,
    /// For standard library modules: the root that provided the file.
    pub stdlib_root: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy)]
pub struct UnitRange {
    pub unit: ModuleId,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone)]
pub struct ModuleGraph {
    pub root: ModuleId,
    pub units: Vec<ModuleUnit>,
    pub ranges: Vec<UnitRange>,
    /// Single merged AST consumed by the checker and code generator.
    pub lowered: Program,
    /// Module key -> module id (used by code generation for symbol prefixes).
    pub module_ids: HashMap<String, ModuleId>,
}

#[derive(Debug, Clone)]
pub struct Loaded {
    pub graph: ModuleGraph,
    pub diagnostics: Vec<ModuleDiagnostic>,
}

impl ModuleGraph {
    pub fn unit(&self, id: ModuleId) -> &ModuleUnit {
        &self.units[id as usize]
    }

    /// Find the module that owns a (base-shifted) source offset.
    pub fn unit_for_offset(&self, offset: usize) -> Option<ModuleId> {
        self.ranges
            .iter()
            .find(|range| offset >= range.start && offset < range.end)
            .map(|range| range.unit)
            .or_else(|| self.units.first().map(|unit| unit.id))
    }

    /// Map a diagnostic produced over the lowered program back to its file.
    pub fn map_lowered_diagnostic(&self, diagnostic: Diagnostic) -> ModuleDiagnostic {
        let unit = self
            .unit_for_offset(diagnostic.span.start.offset)
            .unwrap_or(self.root);
        let start = self.ranges[unit as usize].start;
        let mut diagnostic = diagnostic;
        diagnostic.span = unshift_span(diagnostic.span, start);
        for fix in &mut diagnostic.fixes {
            fix.span = unshift_span(fix.span, start);
        }
        ModuleDiagnostic { unit, diagnostic }
    }
}

fn unshift_span(span: Span, start: usize) -> Span {
    let mut span = span;
    span.start.offset = span.start.offset.saturating_sub(start);
    span.end.offset = span.end.offset.saturating_sub(start);
    span
}

// ---------------------------------------------------------------------------
// Standard library roots (M17)
// ---------------------------------------------------------------------------

/// Validate `--stdlib-dir` / `TESS_STDLIB` roots before any source is read.
pub fn prepare_stdlib_roots(
    cli_dirs: &[String],
    env_value: Option<String>,
) -> Result<StdlibRoots, String> {
    let (raw, source) = if !cli_dirs.is_empty() {
        (cli_dirs.to_vec(), StdlibRootSource::Cli)
    } else if let Some(value) = env_value {
        let mut dirs = Vec::new();
        for part in value.split(';') {
            dirs.push(part.to_string());
        }
        (dirs, StdlibRootSource::Env)
    } else {
        (Vec::new(), StdlibRootSource::None)
    };

    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for raw_dir in raw {
        if raw_dir.is_empty() {
            continue;
        }
        if !is_absolute_path(&raw_dir) {
            return Err(format!("stdlib root must be absolute: {raw_dir}"));
        }
        let trimmed = trim_trailing_separators(&raw_dir);
        if trimmed.is_empty() {
            return Err(format!("stdlib root is not a directory: {raw_dir}"));
        }
        let path = PathBuf::from(&trimmed);
        if !path.is_dir() {
            return Err(format!("stdlib root is not a directory: {trimmed}"));
        }
        let key = trimmed.replace('\\', "/");
        if seen.insert(key) {
            dirs.push(path);
        }
    }
    Ok(StdlibRoots { dirs, source })
}

fn is_absolute_path(raw: &str) -> bool {
    if raw.starts_with('/') || raw.starts_with("\\\\") {
        return true;
    }
    let bytes = raw.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn trim_trailing_separators(raw: &str) -> String {
    let mut value = raw.to_string();
    while value.len() > 1 && (value.ends_with('/') || value.ends_with('\\')) {
        // Keep `C:\` intact; only strip when the remaining prefix is longer
        // than a drive letter.
        if value.len() == 3 && value.as_bytes()[1] == b':' {
            break;
        }
        value.pop();
    }
    value
}

pub fn resolve_stdlib(name: &str, roots: &StdlibRoots) -> StdlibResolution {
    if is_builtin_std(name) {
        return StdlibResolution::Builtin;
    }
    let mut hits = Vec::new();
    for root in &roots.dirs {
        let candidate = root.join(format!("{name}.tess"));
        if candidate.is_file() {
            hits.push(candidate);
        }
    }
    match hits.len() {
        0 => StdlibResolution::Missing,
        1 => StdlibResolution::File(hits.remove(0)),
        _ => StdlibResolution::Ambiguous(hits),
    }
}

// ---------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------

/// A plugin module definition supplied by the driver (M12).
#[derive(Debug, Clone)]
pub struct PluginModuleDef {
    pub alias: String,
    /// Synthetic Tess source for the type-safe call surface.
    pub surface_source: String,
    /// Static (`--plugin-mode=static`) source root, if any.
    pub static_source: Option<PathBuf>,
    pub static_display: Option<String>,
}

/// Module ids created for plugins, keyed by alias.
#[derive(Debug, Default)]
pub struct PluginModuleIds {
    pub api: HashMap<String, ModuleId>,
    pub source: HashMap<String, ModuleId>,
    pub api_keys: HashMap<String, String>,
    pub source_keys: HashMap<String, String>,
}

struct Loader<'a> {
    roots: &'a StdlibRoots,
    root_dir: PathBuf,
    units: Vec<ModuleUnit>,
    identities: HashMap<String, ModuleId>,
    stack: Vec<String>,
    diagnostics: Vec<ModuleDiagnostic>,
    cursor: usize,
    failed: HashSet<ModuleId>,
    plugin_defs: HashMap<String, PluginModuleDef>,
    plugin_api: HashMap<String, ModuleId>,
    plugin_source: HashMap<String, ModuleId>,
}

impl<'a> Loader<'a> {
    fn new(roots: &'a StdlibRoots, root_dir: PathBuf, plugins: &[PluginModuleDef]) -> Self {
        Self {
            roots,
            root_dir,
            units: Vec::new(),
            identities: HashMap::new(),
            stack: Vec::new(),
            diagnostics: Vec::new(),
            cursor: 0,
            failed: HashSet::new(),
            plugin_defs: plugins
                .iter()
                .map(|plugin| (plugin.alias.clone(), plugin.clone()))
                .collect(),
            plugin_api: HashMap::new(),
            plugin_source: HashMap::new(),
        }
    }

    fn error(&mut self, unit: ModuleId, code: &'static str, message: String, span: Span) {
        self.diagnostics.push(ModuleDiagnostic {
            unit,
            diagnostic: Diagnostic::error(code, message, span),
        });
    }

    fn visit(
        &mut self,
        identity: String,
        physical: PathBuf,
        display: String,
        origin: ModuleOrigin,
        stdlib_root: Option<PathBuf>,
        importer: Option<ModuleId>,
        import_span: Option<Span>,
    ) -> Option<ModuleId> {
        if self.stack.iter().any(|entry| entry == &identity) {
            if let (Some(unit), Some(span)) = (importer, import_span) {
                let mut cycle: Vec<String> = self
                    .stack
                    .iter()
                    .map(|entry| {
                        if entry == "<root>" {
                            self.units
                                .first()
                                .map(|unit| unit.display.clone())
                                .unwrap_or_else(|| entry.clone())
                        } else {
                            entry.clone()
                        }
                    })
                    .collect();
                cycle.push(identity.clone());
                let note = format!("cycle: {}", cycle.join(" -> "));
                let diagnostic =
                    Diagnostic::error("E3007", "import cycle detected", span).note("", note);
                self.diagnostics.push(ModuleDiagnostic { unit, diagnostic });
            }
            return None;
        }
        if let Some(id) = self.identities.get(&identity) {
            return Some(*id);
        }

        if !physical.is_file() {
            if let (Some(unit), Some(span)) = (importer, import_span) {
                self.error(unit, "E3005", format!("file not found: `{display}`"), span);
            }
            return None;
        }
        let source = match fs::read_to_string(&physical) {
            Ok(source) => source,
            Err(err) => {
                if let (Some(unit), Some(span)) = (importer, import_span) {
                    self.error(
                        unit,
                        "E3005",
                        format!("cannot read imported file `{display}`: {err}"),
                        span,
                    );
                    return None;
                }
                return None;
            }
        };

        let base = self.cursor;
        self.cursor += source.chars().count() + 1;
        let (program, mut parse_diagnostics) = parse_source_at(&source, base);
        let has_parse_error = parse_diagnostics
            .iter()
            .any(|d| matches!(d.severity, crate::diagnostic::Severity::Error));

        let id = self.units.len() as ModuleId;
        self.identities.insert(identity.clone(), id);
        self.units.push(ModuleUnit {
            id,
            identity: identity.clone(),
            physical: physical.clone(),
            display,
            key: String::new(),
            source,
            program: program.clone(),
            origin,
            imports: Vec::new(),
            stdlib_root,
        });
        parse_diagnostics.sort_by_key(|d| (d.span.start.line, d.span.start.column, d.code));
        for diagnostic in parse_diagnostics {
            self.diagnostics.push(ModuleDiagnostic {
                unit: id,
                diagnostic,
            });
        }
        if has_parse_error {
            self.failed.insert(id);
            return Some(id);
        }

        self.stack.push(identity.clone());
        let mut imports: Vec<ResolvedImport> = Vec::new();
        for decl in &program.decls {
            let Decl::Import(import) = decl else {
                continue;
            };
            if matches!(import.visibility, Visibility::Public) {
                self.error(
                    id,
                    "E3005",
                    "re-exporting imports is not supported in v0.4".to_string(),
                    import.span,
                );
                continue;
            }
            match &import.source {
                ImportSource::File(file) => {
                    let alias = file.alias.name.clone();
                    let path_span = file.path_span;
                    let normalized = match validate_import_path(&file.path) {
                        Ok(path) => path,
                        Err(message) => {
                            let mut diagnostic = Diagnostic::error("E3005", message, path_span);
                            if file.path.contains('\\') {
                                diagnostic = diagnostic.with_fix(
                                    "replace",
                                    path_span,
                                    file.path.replace('\\', "/"),
                                );
                            } else if !file.path.ends_with(".tess") {
                                diagnostic = diagnostic.with_fix(
                                    "append",
                                    path_span,
                                    format!("{}.tess", file.path),
                                );
                            }
                            self.diagnostics.push(ModuleDiagnostic {
                                unit: id,
                                diagnostic,
                            });
                            continue;
                        }
                    };
                    let unit_origin = self.units[id as usize].origin;
                    let unit_identity = self.units[id as usize].identity.clone();
                    let unit_physical = self.units[id as usize].physical.clone();
                    let unit_root = self.units[id as usize].stdlib_root.clone();
                    let child = if unit_origin == ModuleOrigin::Stdlib {
                        let root = unit_root.unwrap_or_else(|| self.root_dir.clone());
                        let parent = unit_physical
                            .parent()
                            .map(FsPath::to_path_buf)
                            .unwrap_or_else(|| self.root_dir.clone());
                        let child_physical = normalize_absolute(&parent.join(&normalized));
                        if !child_physical.starts_with(&root) {
                            self.error(
                                id,
                                "E3005",
                                "standard library file imports must stay inside their root"
                                    .to_string(),
                                path_span,
                            );
                            continue;
                        }
                        let relative = child_physical
                            .strip_prefix(&root)
                            .map(path_to_slashes)
                            .unwrap_or_default();
                        let logical = format!("std/{relative}");
                        self.visit(
                            logical.clone(),
                            child_physical,
                            logical,
                            ModuleOrigin::Stdlib,
                            Some(root),
                            Some(id),
                            Some(path_span),
                        )
                    } else {
                        let dir = unit_identity
                            .rsplit_once('/')
                            .map(|(dir, _)| dir)
                            .unwrap_or("");
                        let child_identity = join_relative(dir, &normalized);
                        // v0.6.14: resolve relative imports against the importing
                        // unit's physical directory so merged plugin dependency
                        // sources outside the root directory (e.g. extracted
                        // `dist/<alias>/deps/<dep>/src`) can import their
                        // siblings, matching the self-hosted loader.
                        let parent = unit_physical
                            .parent()
                            .map(FsPath::to_path_buf)
                            .unwrap_or_else(|| self.root_dir.clone());
                        let child_physical = normalize_absolute(&parent.join(&normalized));
                        self.visit(
                            child_identity.clone(),
                            child_physical,
                            child_identity,
                            ModuleOrigin::File,
                            None,
                            Some(id),
                            Some(path_span),
                        )
                    };
                    if let Some(target) = child {
                        imports.push(ResolvedImport {
                            alias,
                            target: ImportTarget::Module(target),
                            span: file.alias.span,
                        });
                    }
                }
                ImportSource::Module(path) => {
                    let segments: Vec<&str> =
                        path.segments.iter().map(|seg| seg.name.as_str()).collect();
                    let full = segments.join("::");
                    if segments.first() == Some(&"std") {
                        if segments.len() == 2 {
                            let name = segments[1];
                            if is_builtin_std(name) {
                                imports.push(ResolvedImport {
                                    alias: name.to_string(),
                                    target: ImportTarget::Builtin(full),
                                    span: path.span,
                                });
                                continue;
                            }
                            match resolve_stdlib(name, self.roots) {
                                StdlibResolution::Builtin => imports.push(ResolvedImport {
                                    alias: name.to_string(),
                                    target: ImportTarget::Builtin(full),
                                    span: path.span,
                                }),
                                StdlibResolution::File(physical) => {
                                    let logical = format!("std/{name}.tess");
                                    let stdlib_root = physical
                                        .parent()
                                        .map(FsPath::to_path_buf)
                                        .unwrap_or_default();
                                    if let Some(target) = self.visit(
                                        logical.clone(),
                                        physical,
                                        logical,
                                        ModuleOrigin::Stdlib,
                                        Some(stdlib_root),
                                        Some(id),
                                        Some(path.span),
                                    ) {
                                        imports.push(ResolvedImport {
                                            alias: name.to_string(),
                                            target: ImportTarget::Module(target),
                                            span: path.span,
                                        });
                                    }
                                }
                                StdlibResolution::Missing => {
                                    let mut diagnostic = Diagnostic::error(
                                        "E3005",
                                        format!(
                                            "standard library module `{name}` not found in any standard library root"
                                        ),
                                        path.span,
                                    );
                                    if self.roots.dirs.is_empty() {
                                        diagnostic = diagnostic.note(
                                            "",
                                            "no standard library root configured; pass `--stdlib-dir <dir>` or set `TESS_STDLIB`",
                                        );
                                    } else {
                                        for (index, root) in self.roots.dirs.iter().enumerate() {
                                            diagnostic = diagnostic.note(
                                                "",
                                                format!("root {}: {}", index + 1, root.display()),
                                            );
                                        }
                                    }
                                    self.diagnostics.push(ModuleDiagnostic {
                                        unit: id,
                                        diagnostic,
                                    });
                                }
                                StdlibResolution::Ambiguous(hits) => {
                                    let mut diagnostic = Diagnostic::error(
                                        "E3009",
                                        format!(
                                            "standard library module `{name}` is ambiguous across roots"
                                        ),
                                        path.span,
                                    );
                                    for (index, hit) in hits.iter().enumerate() {
                                        diagnostic = diagnostic.note(
                                            "",
                                            format!("found {}: {}", index + 1, hit.display()),
                                        );
                                    }
                                    self.diagnostics.push(ModuleDiagnostic {
                                        unit: id,
                                        diagnostic,
                                    });
                                }
                            }
                        } else if segments.len() > 2 {
                            self.error(
                                id,
                                "E3005",
                                "standard library file modules only support `std::<name>`"
                                    .to_string(),
                                path.span,
                            );
                        } else {
                            imports.push(ResolvedImport {
                                alias: "std".to_string(),
                                target: ImportTarget::Builtin(full),
                                span: path.span,
                            });
                        }
                    } else if segments.len() == 2 && segments[0] == "plugin" {
                        let alias = segments[1];
                        let Some(def) = self.plugin_defs.get(alias).cloned() else {
                            self.error(id, "E9005", format!("unknown plugin `{alias}`"), path.span);
                            continue;
                        };
                        if let Some(physical) = def.static_source.clone() {
                            if !self.plugin_source.contains_key(alias) {
                                let static_display = def
                                    .static_display
                                    .clone()
                                    .unwrap_or_else(|| physical.to_string_lossy().to_string());
                                let identity = relative_identity(&self.root_dir, &physical);
                                if let Some(child) = self.visit(
                                    identity,
                                    physical,
                                    static_display,
                                    ModuleOrigin::File,
                                    None,
                                    Some(id),
                                    Some(path.span),
                                ) {
                                    self.plugin_source.insert(alias.to_string(), child);
                                }
                            }
                        }
                        let api = self.visit_synthetic(alias);
                        imports.push(ResolvedImport {
                            alias: alias.to_string(),
                            target: ImportTarget::Module(api),
                            span: path.span,
                        });
                    } else if let Some(alias) = path.segments.last() {
                        imports.push(ResolvedImport {
                            alias: alias.name.clone(),
                            target: ImportTarget::Builtin(full),
                            span: path.span,
                        });
                    }
                }
            }
        }
        self.stack.pop();

        // Alias conflicts (E3008): repeated alias or clash with a top-level
        // declaration in the same file.
        let decl_names: HashSet<String> = program
            .decls
            .iter()
            .filter_map(top_level_name)
            .map(|ident| ident.name.clone())
            .collect();
        let mut seen_aliases: HashMap<String, Span> = HashMap::new();
        for import in &imports {
            if let Some(first) = seen_aliases.get(&import.alias) {
                let diagnostic = Diagnostic::error(
                    "E3008",
                    format!("duplicate import alias `{}`", import.alias),
                    import.span,
                )
                .note(
                    "",
                    format!(
                        "first imported at line {}, column {}",
                        first.start.line, first.start.column
                    ),
                );
                self.diagnostics.push(ModuleDiagnostic {
                    unit: id,
                    diagnostic,
                });
            } else {
                seen_aliases.insert(import.alias.clone(), import.span);
            }
            if decl_names.contains(&import.alias) {
                self.error(
                    id,
                    "E3008",
                    format!(
                        "import alias `{}` conflicts with a top-level declaration",
                        import.alias
                    ),
                    import.span,
                );
            }
        }

        self.units[id as usize].imports = imports;
        Some(id)
    }
}

impl<'a> Loader<'a> {
    /// Create (or reuse) the synthetic API module for a plugin alias.
    fn visit_synthetic(&mut self, alias: &str) -> ModuleId {
        if let Some(id) = self.plugin_api.get(alias) {
            return *id;
        }
        let Some(def) = self.plugin_defs.get(alias).cloned() else {
            let id = self.units.len() as ModuleId;
            self.plugin_api.insert(alias.to_string(), id);
            return id;
        };
        let identity = format!("plugin-surface/{alias}");
        let base = self.cursor;
        self.cursor += def.surface_source.chars().count() + 1;
        let (program, mut parse_diagnostics) = parse_source_at(&def.surface_source, base);
        let id = self.units.len() as ModuleId;
        self.identities.insert(identity.clone(), id);
        self.units.push(ModuleUnit {
            id,
            identity,
            physical: PathBuf::new(),
            display: format!("<plugin {alias}>"),
            key: String::new(),
            source: def.surface_source.clone(),
            program,
            origin: ModuleOrigin::File,
            imports: Vec::new(),
            stdlib_root: None,
        });
        parse_diagnostics.sort_by_key(|d| (d.span.start.line, d.span.start.column, d.code));
        if parse_diagnostics
            .iter()
            .any(|d| matches!(d.severity, crate::diagnostic::Severity::Error))
        {
            self.failed.insert(id);
        }
        for diagnostic in parse_diagnostics {
            self.diagnostics.push(ModuleDiagnostic {
                unit: id,
                diagnostic,
            });
        }
        self.plugin_api.insert(alias.to_string(), id);
        id
    }
}

fn relative_identity(base: &FsPath, path: &FsPath) -> String {
    match path.strip_prefix(base) {
        Ok(relative) => path_to_slashes(relative),
        Err(_) => path_to_slashes(path),
    }
}

fn top_level_name(decl: &Decl) -> Option<&Ident> {
    match decl {
        Decl::Const(item) => Some(&item.name),
        Decl::TypeAlias(item) => Some(&item.name),
        Decl::Struct(item) => Some(&item.name),
        Decl::Enum(item) => Some(&item.name),
        Decl::Trait(item) => Some(&item.name),
        Decl::Fn(item) => Some(&item.name),
        _ => None,
    }
}

fn parse_source_at(source: &str, offset_base: usize) -> (Program, Vec<Diagnostic>) {
    let (tokens, diagnostics) = lexer::lex_with_offset(source, offset_base);
    let mut parser = parser::Parser::new(tokens, diagnostics);
    let program = parser.parse_program();
    (program, parser.into_diagnostics())
}

/// Load the module graph rooted at `root`.
pub fn load_graph(root: &FsPath, roots: &StdlibRoots) -> Result<Loaded, String> {
    load_graph_with_plugins(root, roots, &[]).map(|(loaded, _)| loaded)
}

/// Load the module graph, resolving `import plugin::<alias>` through the
/// supplied plugin definitions. Returns the ids created for each alias.
pub fn load_graph_with_plugins(
    root: &FsPath,
    roots: &StdlibRoots,
    plugins: &[PluginModuleDef],
) -> Result<(Loaded, PluginModuleIds), String> {
    let display = root.to_string_lossy().to_string();
    if !root.is_file() {
        return Err(format!("cannot read {display}: file not found"));
    }
    let root_dir = root
        .parent()
        .map(FsPath::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let mut loader = Loader::new(roots, root_dir, plugins);
    let read_error = format!("cannot read {display}");
    let identity = "<root>".to_string();
    let Some(root_id) = loader.visit(
        identity,
        root.to_path_buf(),
        display,
        ModuleOrigin::Root,
        None,
        None,
        None,
    ) else {
        return Err(read_error);
    };

    // Module keys: root empty; plugin units receive stable, collision-checked
    // keys; everything else derives from the file stem.
    let mut explicit: HashMap<ModuleId, String> = HashMap::new();
    for (alias, id) in &loader.plugin_source {
        explicit.insert(*id, format!("plugin_{alias}"));
    }
    for (alias, id) in &loader.plugin_api {
        explicit.insert(*id, format!("plugin_{alias}_api"));
    }
    let mut used: HashSet<String> = HashSet::new();
    used.insert(String::new());
    for unit in &mut loader.units {
        if let Some(key) = explicit.get(&unit.id) {
            let mut key = key.clone();
            if used.contains(&key) {
                key = format!("{key}_{}", unit.id);
                while used.contains(&key) {
                    key.push('_');
                }
            }
            used.insert(key.clone());
            unit.key = key;
        }
    }
    for unit in &mut loader.units {
        if unit.id == root_id || !unit.key.is_empty() {
            continue;
        }
        unit.key = module_key(unit.id, &unit.identity, &mut used);
    }

    let ranges: Vec<UnitRange> = loader
        .units
        .iter()
        .scan(0usize, |cursor, unit| {
            let start = *cursor;
            *cursor += unit.source.chars().count() + 1;
            Some(UnitRange {
                unit: unit.id,
                start,
                end: *cursor,
            })
        })
        .collect();

    let module_ids: HashMap<String, ModuleId> = loader
        .units
        .iter()
        .filter(|unit| unit.id != root_id)
        .map(|unit| (unit.key.clone(), unit.id))
        .collect();

    let mut plugin_ids = PluginModuleIds::default();
    for (alias, id) in &loader.plugin_api {
        plugin_ids.api.insert(alias.clone(), *id);
        plugin_ids
            .api_keys
            .insert(alias.clone(), loader.units[*id as usize].key.clone());
    }
    for (alias, id) in &loader.plugin_source {
        plugin_ids.source.insert(alias.clone(), *id);
        plugin_ids
            .source_keys
            .insert(alias.clone(), loader.units[*id as usize].key.clone());
    }

    let (lowered, mut lowering_diagnostics) = lower_graph(&loader.units, root_id, &module_ids);
    let mut diagnostics = std::mem::take(&mut loader.diagnostics);
    diagnostics.append(&mut lowering_diagnostics);
    diagnostics.sort_by_key(|entry| {
        (
            entry.unit,
            entry.diagnostic.span.start.line,
            entry.diagnostic.span.start.column,
            entry.diagnostic.code,
        )
    });

    Ok((
        Loaded {
            graph: ModuleGraph {
                root: root_id,
                units: loader.units,
                ranges,
                lowered,
                module_ids,
            },
            diagnostics,
        },
        plugin_ids,
    ))
}

// ---------------------------------------------------------------------------
// Module keys (Appendix A)
// ---------------------------------------------------------------------------

fn module_key(id: ModuleId, identity: &str, used: &mut HashSet<String>) -> String {
    if id == 0 {
        return String::new();
    }
    let stem = FsPath::new(identity)
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_else(|| "mod".to_string());
    let mut key = String::new();
    for ch in stem.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            key.push(ch);
        } else {
            key.push('_');
        }
    }
    while key.contains("__") {
        key = key.replace("__", "_");
    }
    key = key.trim_matches('_').to_string();
    if key.is_empty() {
        key = "mod".to_string();
    }
    if key.chars().next().is_some_and(|ch| ch.is_ascii_digit()) {
        key = format!("_{key}");
    }
    if used.contains(&key) {
        key = format!("{key}_{id}");
        while used.contains(&key) {
            key.push('_');
        }
    }
    used.insert(key.clone());
    key
}

// ---------------------------------------------------------------------------
// Import path validation (M13)
// ---------------------------------------------------------------------------

fn validate_import_path(raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Err("file import path must not be empty".to_string());
    }
    if raw.starts_with('/') || raw.starts_with('\\') || raw.starts_with("//") {
        return Err("absolute paths are not allowed in file imports".to_string());
    }
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err("absolute paths are not allowed in file imports".to_string());
    }
    if raw.contains('\\') {
        return Err("file import paths must use `/`".to_string());
    }
    if !raw.ends_with(".tess") {
        return Err("file import path must end with `.tess`".to_string());
    }
    let normalized = normalize_relative(raw);
    if normalized.is_empty() {
        return Err("file import path must not be empty".to_string());
    }
    Ok(normalized)
}

fn normalize_relative(raw: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in raw.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if matches!(parts.last(), Some(last) if *last != "..") {
                    parts.pop();
                } else {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn join_relative(dir: &str, raw: &str) -> String {
    if dir.is_empty() {
        normalize_relative(raw)
    } else {
        normalize_relative(&format!("{dir}/{raw}"))
    }
}

fn normalize_absolute(path: &FsPath) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

fn path_to_slashes(path: &FsPath) -> String {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().to_string()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

// ---------------------------------------------------------------------------
// Lowering: canonical names, aliases, visibility
// ---------------------------------------------------------------------------

fn lower_graph(
    units: &[ModuleUnit],
    root: ModuleId,
    module_ids: &HashMap<String, ModuleId>,
) -> (Program, Vec<ModuleDiagnostic>) {
    let mut decls = Vec::new();
    let mut diagnostics = Vec::new();
    let root_span = units[root as usize].program.span;
    for unit in units {
        let mut rewriter = Rewriter::new(unit, units, root, module_ids);
        rewriter.run(&mut decls);
        diagnostics.append(&mut rewriter.diagnostics);
    }
    (
        Program {
            decls,
            span: root_span,
        },
        diagnostics,
    )
}

struct Rewriter<'a> {
    unit: &'a ModuleUnit,
    units: &'a [ModuleUnit],
    is_root: bool,
    local_types: HashMap<String, String>,
    local_values: HashMap<String, String>,
    private_types: HashSet<String>,
    decl_visibility: Vec<HashMap<String, Visibility>>,
    aliases: HashMap<String, ImportTarget>,
    builtin_unique: HashMap<String, String>,
    scopes: Vec<HashSet<String>>,
    generics: Vec<HashSet<String>>,
    diagnostics: Vec<ModuleDiagnostic>,
}

impl<'a> Rewriter<'a> {
    fn new(
        unit: &'a ModuleUnit,
        units: &'a [ModuleUnit],
        root: ModuleId,
        _module_ids: &'a HashMap<String, ModuleId>,
    ) -> Self {
        let is_root = unit.id == root;
        let mut local_types = HashMap::new();
        let mut local_values = HashMap::new();
        let mut local_names = HashSet::new();
        let mut private_types = HashSet::new();
        for decl in &unit.program.decls {
            match decl {
                Decl::Struct(item) => {
                    local_types.insert(
                        item.name.name.clone(),
                        canonical(unit, &item.name.name, is_root),
                    );
                    local_names.insert(item.name.name.clone());
                    if matches!(item.visibility, Visibility::Private) {
                        private_types.insert(canonical(unit, &item.name.name, is_root));
                    }
                }
                Decl::Enum(item) => {
                    local_types.insert(
                        item.name.name.clone(),
                        canonical(unit, &item.name.name, is_root),
                    );
                    local_names.insert(item.name.name.clone());
                    if matches!(item.visibility, Visibility::Private) {
                        private_types.insert(canonical(unit, &item.name.name, is_root));
                    }
                }
                Decl::Trait(item) => {
                    local_types.insert(
                        item.name.name.clone(),
                        canonical(unit, &item.name.name, is_root),
                    );
                    local_names.insert(item.name.name.clone());
                    if matches!(item.visibility, Visibility::Private) {
                        private_types.insert(canonical(unit, &item.name.name, is_root));
                    }
                }
                Decl::TypeAlias(item) => {
                    local_types.insert(
                        item.name.name.clone(),
                        canonical(unit, &item.name.name, is_root),
                    );
                    local_names.insert(item.name.name.clone());
                    if matches!(item.visibility, Visibility::Private) {
                        private_types.insert(canonical(unit, &item.name.name, is_root));
                    }
                }
                Decl::Fn(item) => {
                    local_values.insert(
                        item.name.name.clone(),
                        canonical(unit, &item.name.name, is_root),
                    );
                    local_names.insert(item.name.name.clone());
                }
                Decl::Const(item) => {
                    local_values.insert(
                        item.name.name.clone(),
                        canonical(unit, &item.name.name, is_root),
                    );
                    local_names.insert(item.name.name.clone());
                }
                _ => {}
            }
        }
        let mut aliases = HashMap::new();
        for import in &unit.imports {
            aliases
                .entry(import.alias.clone())
                .or_insert_with(|| import.target.clone());
        }
        // Unique aliases for built-in standard library imports in non-root
        // modules: the merged program shares one import table.
        let mut builtin_unique = HashMap::new();
        let mut used_aliases = local_names.clone();
        if !is_root {
            for decl in &unit.program.decls {
                let Decl::Import(import) = decl else {
                    continue;
                };
                let Some(alias) = import.alias_name() else {
                    continue;
                };
                if !matches!(aliases.get(&alias.name), Some(ImportTarget::Builtin(_))) {
                    continue;
                }
                let mut unique = format!("{}__m{}", alias.name, unit.id);
                while used_aliases.contains(&unique) {
                    unique.push('_');
                }
                used_aliases.insert(unique.clone());
                builtin_unique.insert(alias.name.clone(), unique);
            }
        }
        let decl_visibility = units
            .iter()
            .map(|unit| {
                let mut map = HashMap::new();
                for decl in &unit.program.decls {
                    if let Some(name) = top_level_name(decl) {
                        let visibility = match decl {
                            Decl::Const(item) => item.visibility,
                            Decl::TypeAlias(item) => item.visibility,
                            Decl::Struct(item) => item.visibility,
                            Decl::Enum(item) => item.visibility,
                            Decl::Trait(item) => item.visibility,
                            Decl::Fn(item) => item.visibility,
                            _ => Visibility::Private,
                        };
                        map.insert(name.name.clone(), visibility);
                    }
                }
                map
            })
            .collect();
        Self {
            unit,
            units,
            is_root,
            local_types,
            local_values,
            private_types,
            decl_visibility,
            aliases,
            builtin_unique,
            scopes: Vec::new(),
            generics: Vec::new(),
            diagnostics: Vec::new(),
        }
    }

    fn canonical(&self, name: &str) -> String {
        canonical(self.unit, name, self.is_root)
    }

    fn error(&mut self, code: &'static str, message: String, span: Span) {
        self.diagnostics.push(ModuleDiagnostic {
            unit: self.unit.id,
            diagnostic: Diagnostic::error(code, message, span),
        });
    }

    fn run(&mut self, out: &mut Vec<Decl>) {
        for decl in &self.unit.program.decls {
            match decl {
                Decl::Import(import) => {
                    if let Some(path) = import.module_path() {
                        if !self.is_root {
                            if let Some(alias) = import.alias_name() {
                                if let Some(unique) = self.builtin_unique.get(&alias.name) {
                                    out.push(Decl::Import(ImportDecl {
                                        visibility: Visibility::Private,
                                        source: ImportSource::Module(path.clone()),
                                        alias: Some(Ident::new(unique.clone(), alias.span)),
                                        span: import.span,
                                    }));
                                }
                            }
                        } else {
                            out.push(Decl::Import(import.clone()));
                        }
                    }
                }
                Decl::Test(_) if !self.is_root => {}
                _ => {
                    let mut decl = decl.clone();
                    self.rewrite_decl(&mut decl);
                    out.push(decl);
                }
            }
        }
    }

    fn rewrite_decl(&mut self, decl: &mut Decl) {
        match decl {
            Decl::Const(item) => {
                let original_name = item.name.name.clone();
                let name_span = item.name.span;
                if !self.is_root {
                    item.name.name = self.canonical(&original_name);
                }
                self.rewrite_type_expr(&mut item.ty);
                self.rewrite_expr(&mut item.value);
                self.check_exposed_private(&original_name, name_span, &item.ty, None);
            }
            Decl::TypeAlias(item) => {
                let original_name = item.name.name.clone();
                let name_span = item.name.span;
                if !self.is_root {
                    item.name.name = self.canonical(&original_name);
                }
                self.rewrite_type_expr(&mut item.ty);
                self.check_exposed_private(&original_name, name_span, &item.ty, None);
            }
            Decl::Struct(item) => {
                if !self.is_root {
                    item.name.name = self.canonical(&item.name.name.clone());
                }
                self.push_generics(&item.generics);
                for field in &mut item.fields {
                    self.rewrite_type_expr(&mut field.ty);
                    if let Some(default) = &mut field.default {
                        self.rewrite_expr(default);
                    }
                }
                self.pop_generics();
            }
            Decl::Enum(item) => {
                if !self.is_root {
                    item.name.name = self.canonical(&item.name.name.clone());
                }
                self.push_generics(&item.generics);
                for variant in &mut item.variants {
                    for payload in &mut variant.payload {
                        self.rewrite_type_expr(payload);
                    }
                }
                self.pop_generics();
            }
            Decl::Trait(item) => {
                if !self.is_root {
                    item.name.name = self.canonical(&item.name.name.clone());
                }
                self.push_generics(&item.generics);
                for method in &mut item.methods {
                    self.push_scope();
                    for param in &mut method.sig.params {
                        if let Some(ty) = &mut param.ty {
                            self.rewrite_type_expr(ty);
                        }
                        self.scopes
                            .last_mut()
                            .unwrap()
                            .insert(param.name.name.clone());
                    }
                    self.rewrite_type_expr(&mut method.sig.ret);
                    if let Some(body) = &mut method.default {
                        self.rewrite_block(body);
                    }
                    self.pop_scope();
                }
                self.pop_generics();
            }
            Decl::Impl(item) => {
                self.rewrite_type_expr(&mut item.self_ty);
                if let Some(trait_ty) = &mut item.trait_ty {
                    self.rewrite_type_expr(trait_ty);
                }
                if let Some(name) = type_path_name(&item.self_ty) {
                    if let Some((prefix, _)) = name.split_once("::") {
                        if prefix != self.unit.key {
                            self.error(
                                "E3011",
                                format!("cannot implement a type from another module (`{name}`)"),
                                item.self_ty.span,
                            );
                        }
                    }
                }
                for method in &mut item.methods {
                    self.rewrite_fn(method, true);
                }
            }
            Decl::Fn(item) => {
                let original_name = item.name.name.clone();
                self.rewrite_fn(item, false);
                self.check_exposed_private(
                    &original_name,
                    item.name.span,
                    &item.ret,
                    Some(&item.params),
                );
            }
            Decl::Test(item) => {
                self.push_scope();
                self.rewrite_block(&mut item.body);
                self.pop_scope();
            }
            Decl::Import(_) => {}
        }
    }

    fn rewrite_fn(&mut self, item: &mut FnDecl, is_method: bool) {
        if !self.is_root && !is_method {
            item.name.name = self.canonical(&item.name.name.clone());
        }
        self.push_generics(&item.generics);
        self.push_scope();
        for param in &mut item.params {
            if let Some(ty) = &mut param.ty {
                self.rewrite_type_expr(ty);
            }
            self.scopes
                .last_mut()
                .unwrap()
                .insert(param.name.name.clone());
        }
        self.rewrite_type_expr(&mut item.ret);
        if let Some(where_clause) = &mut item.where_clause {
            for predicate in &mut where_clause.predicates {
                for bound in &mut predicate.bounds {
                    self.rewrite_type_path(bound);
                }
            }
        }
        self.rewrite_block(&mut item.body);
        self.pop_scope();
        self.pop_generics();
    }

    fn push_generics(&mut self, generics: &Option<Generics>) {
        let mut names = HashSet::new();
        if let Some(generics) = generics {
            for param in &generics.params {
                names.insert(param.name.name.clone());
            }
        }
        self.generics.push(names);
    }

    fn pop_generics(&mut self) {
        self.generics.pop();
    }

    fn push_scope(&mut self) {
        self.scopes.push(HashSet::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn bind(&mut self, name: String) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name);
        }
    }

    fn is_bound(&self, name: &str) -> bool {
        self.scopes.iter().rev().any(|scope| scope.contains(name))
    }

    fn is_generic(&self, name: &str) -> bool {
        self.generics.iter().rev().any(|scope| scope.contains(name))
    }

    // -- types -----------------------------------------------------------

    fn rewrite_type_expr(&mut self, ty: &mut TypeExpr) {
        match &mut ty.kind {
            TypeExprKind::Path { path, args } => {
                self.rewrite_type_path(path);
                for arg in args {
                    self.rewrite_type_expr(arg);
                }
            }
            TypeExprKind::Array { elem, len } => {
                self.rewrite_type_expr(elem);
                if let Some(len) = len {
                    self.rewrite_expr(len);
                }
            }
            TypeExprKind::Ref { ty, .. } => self.rewrite_type_expr(ty),
            TypeExprKind::Fn { params, ret } => {
                for param in params {
                    self.rewrite_type_expr(param);
                }
                self.rewrite_type_expr(ret);
            }
            TypeExprKind::Option(inner) => self.rewrite_type_expr(inner),
            TypeExprKind::Unit | TypeExprKind::Error => {}
        }
    }

    fn rewrite_type_path(&mut self, path: &mut Path) {
        if path.segments.is_empty() {
            return;
        }
        let first = path.segments[0].name.clone();
        if first == "Self" || is_prelude_type(&first) || self.is_generic(&first) {
            return;
        }
        if path.segments.len() >= 2 {
            if let Some(target) = self.aliases.get(&first).cloned() {
                if let ImportTarget::Module(id) = target {
                    let member = path.segments[1].name.clone();
                    self.check_export_visible(id, &member, path.span);
                    let key = self.module_key(id);
                    let canonical = format!("{key}::{member}");
                    let span = path.span;
                    path.segments = vec![Ident::new(canonical, path.segments[1].span)];
                    path.span = span;
                    return;
                }
                return;
            }
        }
        if let Some(canonical) = self.local_types.get(&first).cloned() {
            path.segments[0].name = canonical;
        }
    }

    fn module_key(&self, id: ModuleId) -> String {
        self.units[id as usize].key.clone()
    }

    fn check_export_visible(&mut self, target: ModuleId, member: &str, span: Span) {
        if let Some(visibility) = self.decl_visibility[target as usize].get(member) {
            if matches!(visibility, Visibility::Private) {
                self.error(
                    "E3002",
                    format!(
                        "`{member}` is private in `{}`",
                        self.units[target as usize].display
                    ),
                    span,
                );
            }
        }
    }

    fn check_exposed_private(
        &mut self,
        name: &str,
        span: Span,
        ty: &TypeExpr,
        params: Option<&[Param]>,
    ) {
        let Some(decl) = self
            .unit
            .program
            .decls
            .iter()
            .find(|decl| top_level_name(decl).is_some_and(|ident| ident.name == name))
        else {
            return;
        };
        let visibility = match decl {
            Decl::Const(item) => item.visibility,
            Decl::TypeAlias(item) => item.visibility,
            Decl::Fn(item) => item.visibility,
            _ => return,
        };
        if !matches!(visibility, Visibility::Public) || self.private_types.is_empty() {
            return;
        }
        let mut exposed = type_expr_mentions(ty, &self.private_types);
        if let Some(params) = params {
            for param in params {
                if let Some(ty) = &param.ty {
                    exposed = exposed || type_expr_mentions(ty, &self.private_types);
                }
            }
        }
        if exposed {
            self.error(
                "E3010",
                format!("public declaration `{name}` exposes a private type"),
                span,
            );
        }
    }

    // -- expressions -----------------------------------------------------

    fn rewrite_block(&mut self, block: &mut Block) {
        self.push_scope();
        for stmt in &mut block.stmts {
            self.rewrite_stmt(stmt);
        }
        self.pop_scope();
    }

    fn rewrite_stmt(&mut self, stmt: &mut Stmt) {
        match stmt {
            Stmt::Let(item) => {
                if let Some(ty) = &mut item.ty {
                    self.rewrite_type_expr(ty);
                }
                self.rewrite_expr(&mut item.value);
                self.bind(item.name.name.clone());
            }
            Stmt::Expr(item) => self.rewrite_expr(&mut item.expr),
            Stmt::Assign(item) => {
                self.rewrite_expr(&mut item.target);
                self.rewrite_expr(&mut item.value);
            }
            Stmt::If(item) => {
                self.rewrite_expr(&mut item.cond);
                self.rewrite_block(&mut item.then_block);
                if let Some(branch) = &mut item.else_branch {
                    match branch {
                        ElseBranch::ElseIf(stmt) => {
                            let mut nested = Stmt::If((**stmt).clone());
                            self.rewrite_stmt(&mut nested);
                            if let Stmt::If(inner) = nested {
                                **stmt = inner;
                            }
                        }
                        ElseBranch::Else(block) => self.rewrite_block(block),
                    }
                }
            }
            Stmt::While(item) => {
                self.rewrite_expr(&mut item.cond);
                self.rewrite_block(&mut item.body);
            }
            Stmt::For(item) => {
                self.rewrite_expr(&mut item.iter);
                if let Some(end) = &mut item.range_end {
                    self.rewrite_expr(end);
                }
                self.push_scope();
                self.bind(item.var.name.clone());
                self.rewrite_block(&mut item.body);
                self.pop_scope();
            }
            Stmt::Match(item) => {
                self.rewrite_expr(&mut item.scrutinee);
                for arm in &mut item.arms {
                    self.push_scope();
                    if let Some(pattern) = &mut arm.pattern {
                        self.rewrite_pattern(pattern);
                    }
                    self.rewrite_block(&mut arm.body);
                    self.pop_scope();
                }
            }
            Stmt::Return(item) => {
                if let Some(value) = &mut item.value {
                    self.rewrite_expr(value);
                }
            }
            Stmt::Break(_) | Stmt::Continue(_) => {}
            Stmt::Block(block) => self.rewrite_block(block),
        }
    }

    fn rewrite_pattern(&mut self, pattern: &mut Pattern) {
        if let PatternKind::Variant { name, args } = &mut pattern.kind {
            if let Some(args) = args {
                for arg in args {
                    self.rewrite_pattern(arg);
                }
            } else if !matches!(name.name.as_str(), "some" | "none" | "ok" | "err") {
                self.bind(name.name.clone());
            }
        }
    }

    fn rewrite_expr(&mut self, expr: &mut Expr) {
        match &mut expr.kind {
            ExprKind::Path(path) => self.rewrite_value_path(path),
            ExprKind::Call { callee, args } => {
                self.rewrite_expr(callee);
                for arg in args {
                    self.rewrite_expr(arg);
                }
            }
            ExprKind::MethodCall { receiver, args, .. } => {
                self.rewrite_expr(receiver);
                for arg in args {
                    self.rewrite_expr(arg);
                }
            }
            ExprKind::Field { receiver, .. } => self.rewrite_expr(receiver),
            ExprKind::Index { target, index } => {
                self.rewrite_expr(target);
                self.rewrite_expr(index);
            }
            ExprKind::Unary { operand, .. } => self.rewrite_expr(operand),
            ExprKind::Binary { left, right, .. } => {
                self.rewrite_expr(left);
                self.rewrite_expr(right);
            }
            ExprKind::Cast { expr, ty, .. } => {
                self.rewrite_expr(expr);
                self.rewrite_type_expr(ty);
            }
            ExprKind::Try(inner) => self.rewrite_expr(inner),
            ExprKind::Array(items) => {
                for item in items {
                    self.rewrite_expr(item);
                }
            }
            ExprKind::ArrayRepeat { elem, len } => {
                self.rewrite_expr(elem);
                self.rewrite_expr(len);
            }
            ExprKind::StructLiteral { ty, fields } => {
                self.rewrite_type_path(ty);
                for field in fields {
                    self.rewrite_expr(&mut field.value);
                }
            }
            ExprKind::Lambda { params, ret, body } => {
                self.push_scope();
                for param in params.iter_mut() {
                    if let Some(ty) = &mut param.ty {
                        self.rewrite_type_expr(ty);
                    }
                    self.bind(param.name.name.clone());
                }
                self.rewrite_type_expr(ret);
                self.rewrite_block(body);
                self.pop_scope();
            }
            ExprKind::Paren(inner) => self.rewrite_expr(inner),
            ExprKind::UnsafeBlock(block) => self.rewrite_block(block),
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Str(_)
            | ExprKind::Char(_)
            | ExprKind::Bool(_)
            | ExprKind::Unit
            | ExprKind::None
            | ExprKind::SelfExpr
            | ExprKind::Error => {}
        }
    }

    fn rewrite_value_path(&mut self, path: &mut Path) {
        if path.segments.is_empty() {
            return;
        }
        let first = path.segments[0].name.clone();
        if path.segments.len() == 1 {
            if self.is_bound(&first) {
                return;
            }
            if let Some(canonical) = self.local_values.get(&first).cloned() {
                path.segments[0].name = canonical;
            }
            return;
        }
        if let Some(target) = self.aliases.get(&first).cloned() {
            match target {
                ImportTarget::Builtin(_) => {
                    if !self.is_root {
                        if let Some(unique) = self.builtin_unique.get(&first) {
                            path.segments[0].name = unique.clone();
                        }
                    }
                }
                ImportTarget::Module(id) => {
                    let member = path.segments[1].name.clone();
                    self.check_export_visible(id, &member, path.span);
                    let key = self.module_key(id);
                    if path.segments.len() == 2 {
                        // `alias::member` names a function, constant or type
                        // exported by the imported module; collapse it to one
                        // canonical segment so the single-program checker and
                        // code generator resolve it like a local declaration.
                        let canonical = format!("{key}::{member}");
                        let span = path.span;
                        path.segments = vec![Ident::new(canonical, path.segments[1].span)];
                        path.span = span;
                    } else {
                        // `alias::Type::member` (enum variant or associated
                        // function): keep the canonical type as the first
                        // segment so variant/assoc lookup still works.
                        let canonical = format!("{key}::{member}");
                        path.segments[1].name = canonical;
                        path.segments.remove(0);
                    }
                }
            }
            return;
        }
        if let Some(canonical) = self.local_types.get(&first).cloned() {
            path.segments[0].name = canonical;
        }
    }
}

fn canonical(unit: &ModuleUnit, name: &str, is_root: bool) -> String {
    if is_root || unit.key.is_empty() {
        name.to_string()
    } else {
        format!("{}::{name}", unit.key)
    }
}

fn type_path_name(ty: &TypeExpr) -> Option<String> {
    match &ty.kind {
        TypeExprKind::Path { path, .. } => path.last().map(|ident| ident.name.clone()),
        _ => None,
    }
}

fn type_expr_mentions(ty: &TypeExpr, names: &HashSet<String>) -> bool {
    match &ty.kind {
        TypeExprKind::Path { path, args } => {
            if let Some(last) = path.last() {
                if names.contains(&last.name) {
                    return true;
                }
            }
            args.iter().any(|arg| type_expr_mentions(arg, names))
        }
        TypeExprKind::Array { elem, len } => {
            type_expr_mentions(elem, names)
                || len
                    .as_ref()
                    .is_some_and(|len| expr_mentions_type(len, names))
        }
        TypeExprKind::Ref { ty, .. } => type_expr_mentions(ty, names),
        TypeExprKind::Fn { params, ret } => {
            params.iter().any(|param| type_expr_mentions(param, names))
                || type_expr_mentions(ret, names)
        }
        TypeExprKind::Option(inner) => type_expr_mentions(inner, names),
        TypeExprKind::Unit | TypeExprKind::Error => false,
    }
}

fn expr_mentions_type(expr: &Expr, names: &HashSet<String>) -> bool {
    match &expr.kind {
        ExprKind::Path(path) => path.last().is_some_and(|ident| names.contains(&ident.name)),
        ExprKind::Paren(inner) | ExprKind::Try(inner) | ExprKind::Unary { operand: inner, .. } => {
            expr_mentions_type(inner, names)
        }
        ExprKind::Binary { left, right, .. } => {
            expr_mentions_type(left, names) || expr_mentions_type(right, names)
        }
        _ => false,
    }
}

fn is_prelude_type(name: &str) -> bool {
    matches!(
        name,
        "Int"
            | "I8"
            | "I16"
            | "I32"
            | "I64"
            | "U8"
            | "U16"
            | "U32"
            | "U64"
            | "Float"
            | "F32"
            | "F64"
            | "Bool"
            | "String"
            | "Char"
            | "Unit"
            | "Error"
            | "Output"
            | "Option"
            | "Result"
    )
}
