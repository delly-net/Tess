//! M12: Tess dynamic plugins and source plugins (L2).
//!
//! The compiler turns every plugin export listed in `.tessabi.json` into a
//! synthetic Tess wrapper that returns `Result<T, Error>` and calls a bridge
//! generated as MIR (M22H, see [`crate::bridge`]). The bridge performs ABI
//! marshalling for dynamic plugins (views, handle copy/release, status
//! mapping) and direct calls with a panic guard for static (bundled) plugins.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::abi::{
    self, AbiDiagnostic, AbiTy, Contract, ExportEntry, ExportInfo, LibSection, Manifest,
};
use crate::ast::{Decl, Program};
use crate::diagnostic::Diagnostic;
use crate::span::Span;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginMode {
    Dynamic,
    Static,
}

impl PluginMode {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "dynamic" => Some(PluginMode::Dynamic),
            "static" => Some(PluginMode::Static),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            PluginMode::Dynamic => "dynamic",
            PluginMode::Static => "static",
        }
    }
}

/// Home directory used for leading-`~` expansion (v0.6.22): Windows prefers
/// `USERPROFILE`, other platforms prefer `HOME`; the other variable is the
/// fallback.
fn home_dir() -> Option<PathBuf> {
    let keys: [&str; 2] = if cfg!(windows) {
        ["USERPROFILE", "HOME"]
    } else {
        ["HOME", "USERPROFILE"]
    };
    for key in keys {
        if let Some(value) = std::env::var_os(key) {
            if !value.is_empty() {
                return Some(PathBuf::from(value));
            }
        }
    }
    None
}

/// Expand a leading `~` / `~/` / `~\` entry to the home directory; other
/// entries (including `~user/...`) are returned unchanged (v0.6.22).
fn expand_home_entry(entry: &str) -> String {
    let rest = if entry == "~" {
        Some("")
    } else if let Some(rest) = entry.strip_prefix("~/") {
        Some(rest)
    } else if let Some(rest) = entry.strip_prefix("~\\") {
        Some(rest)
    } else {
        None
    };
    let Some(rest) = rest else {
        return entry.to_string();
    };
    let Some(home) = home_dir() else {
        return entry.to_string();
    };
    if rest.is_empty() {
        return home.to_string_lossy().to_string();
    }
    home.join(rest).to_string_lossy().to_string()
}

/// Resolve one plugin directory entry: leading `~` expands to the home
/// directory; absolute paths (including expanded ones) are kept as-is;
/// relative entries join the manifest directory (v0.6.21/v0.6.22).
fn resolve_plugin_dir_entry(manifest_dir: &Path, entry: &str) -> PathBuf {
    let expanded = expand_home_entry(entry);
    let path = Path::new(&expanded);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        manifest_dir.join(path)
    }
}

/// Resolve external plugin directories in search order: `[build] plugin-dirs`
/// entries first (v0.6.21), then `[package] plugins_dir` (v0.6.22). Relative
/// entries are joined to the manifest directory; leading `~` expands to the
/// home directory.
pub fn manifest_plugin_dirs(manifest_dir: &Path, manifest: &Manifest) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(build) = &manifest.build {
        for entry in &build.plugin_dirs {
            if entry.is_empty() {
                continue;
            }
            dirs.push(resolve_plugin_dir_entry(manifest_dir, entry));
        }
    }
    if let Some(entry) = &manifest.package_plugins_dir {
        if !entry.is_empty() {
            dirs.push(resolve_plugin_dir_entry(manifest_dir, entry));
        }
    }
    dirs
}

/// Resolve a plugin-declared relative path (`source` / `abi` / `tlb`) by
/// searching `plugin_dirs` in order first; fall back to the project manifest
/// directory when no external directory contains the file (v0.6.21).
pub fn resolve_plugin_path(manifest_dir: &Path, plugin_dirs: &[PathBuf], rel: &str) -> PathBuf {
    for dir in plugin_dirs {
        let candidate = dir.join(rel);
        if candidate.is_file() {
            return candidate;
        }
    }
    manifest_dir.join(rel)
}

/// Effective build mode: CLI > `[build] plugin-mode` > `dynamic`.
pub fn resolve_mode(cli: Option<&str>, manifest: &Manifest) -> Result<PluginMode, String> {
    if let Some(value) = cli {
        return PluginMode::parse(value).ok_or_else(|| {
            format!("`--plugin-mode` must be `dynamic` or `static`, found `{value}`")
        });
    }
    if let Some(build) = &manifest.build {
        if let Some(value) = &build.plugin_mode {
            return PluginMode::parse(value).ok_or_else(|| {
                format!("`[build] plugin-mode` must be `dynamic` or `static`, found `{value}`")
            });
        }
    }
    Ok(PluginMode::Dynamic)
}

/// v0.6.12: a plugin that references a dependency declared
/// `export = "dynamic"` must itself be compiled in `dynamic` mode; `static`
/// builds cannot bundle or materialise a dynamically linked dependency.
pub fn dynamic_dependency_static_error(
    subject: Option<&str>,
    dependency: &str,
    export: &str,
) -> String {
    match subject {
        Some(subject) => format!(
            "E4020: plugin `{subject}` depends on plugin `{dependency}` with `export = \"{export}\"`; the referencing plugin must be compiled with `--plugin-mode=dynamic`"
        ),
        None => format!(
            "E4020: dependent plugin `{dependency}` uses `export = \"{export}\"`; the referencing plugin must be compiled with `--plugin-mode=dynamic`"
        ),
    }
}

/// One plugin after manifest + contract validation.
#[derive(Debug, Clone)]
pub struct PluginSpec {
    pub alias: String,
    pub mode: PluginMode,
    pub contract: Contract,
    pub abi_path: PathBuf,
    pub abi_display: String,
    pub source_path: Option<PathBuf>,
    pub source_display: Option<String>,
    /// Prebuilt `.tlb` Tess Library archive (v0.6.6).
    pub tlb_path: Option<PathBuf>,
    pub tlb_display: Option<String>,
    /// Dynamic library path (explicit `path`, or the auto-build target).
    pub lib_path: Option<PathBuf>,
    /// Optional SHA-256 digest verified before dynamic loading (R1105).
    pub sha256: Option<String>,
    /// Per-plugin output directory for the generated `.dll`/`.so` (v0.6.10).
    pub output: Option<String>,
    /// Host `[package] version` used in `<alias>.<version>.<ext>` (v0.6.10).
    pub library_version: String,
    /// Static plugin source unit id, filled in after the module graph loads.
    pub static_unit: Option<u32>,
    /// Module key of the synthetic API module (set after graph loading).
    pub api_key: String,
    /// Module key of the static plugin source root (set after graph loading).
    pub source_key: String,
}

#[derive(Debug, Default)]
pub struct PluginSetup {
    pub mode: Option<PluginMode>,
    pub specs: Vec<PluginSpec>,
    pub diagnostics: Vec<AbiDiagnostic>,
}

/// Validate `[plugins.*]` against the effective build mode and load every
/// contract. File IO and contract errors become E9005/E9007/E9008.
pub fn load_plugins(
    manifest_dir: &Path,
    manifest: &Manifest,
    manifest_file: &str,
    manifest_source: &str,
    mode: PluginMode,
) -> PluginSetup {
    let mut setup = PluginSetup {
        mode: Some(mode),
        specs: Vec::new(),
        diagnostics: Vec::new(),
    };
    let mut manifest_errors: Vec<AbiDiagnostic> = Vec::new();
    let plugin_dirs = manifest_plugin_dirs(manifest_dir, manifest);
    for plugin in &manifest.plugins {
        let mut failed = false;
        let mut error = |code: &'static str, message: String| {
            manifest_errors.push(AbiDiagnostic::source(
                Diagnostic::error(code, message, Span::default()),
                manifest_file,
                manifest_source,
            ));
        };

        if plugin.abi.as_deref().unwrap_or("").is_empty() && plugin.tlb.is_none() {
            // `parse_manifest` already reports E9005 for the missing field.
            failed = true;
        }
        if mode == PluginMode::Static && plugin.source.is_none() && plugin.tlb.is_none() {
            error(
                "E9007",
                format!(
                    "plugin `{}` requires `source` or `tlb` in static mode",
                    plugin.alias
                ),
            );
            failed = true;
        }
        if mode == PluginMode::Dynamic
            && plugin.source.is_none()
            && plugin.tlb.is_none()
        {
            error(
                "E9008",
                format!(
                    "plugin `{}` requires `source` or `tlb` in dynamic mode",
                    plugin.alias
                ),
            );
            failed = true;
        }

        let abi_text = plugin.abi.clone().unwrap_or_default();
        if !abi_text.is_empty()
            && (abi_text.starts_with('/') || abi_text.starts_with('\\') || abi_text.contains(".."))
        {
            error(
                "E9005",
                format!(
                    "plugin `{}` `abi` must be relative and must not escape its directory",
                    plugin.alias
                ),
            );
            failed = true;
        }

        // v0.6.6: a `.tlb` archive can supply the contract when `abi` is omitted.
        let tlb_path = plugin
            .tlb
            .as_ref()
            .map(|tlb| resolve_plugin_path(manifest_dir, &plugin_dirs, tlb));
        let tlb_display = tlb_path
            .as_ref()
            .map(|path| path.to_string_lossy().to_string());
        let tlb_archive = match &tlb_path {
            Some(path) => match fs::read(path) {
                Ok(bytes) => match crate::tlb::unpack_tlb(&bytes) {
                    Ok(archive) => {
                        if archive.meta.alias != plugin.alias {
                            error(
                                "E9007",
                                format!(
                                    "plugin `{}` tlb archive declares alias `{}`",
                                    plugin.alias, archive.meta.alias
                                ),
                            );
                            failed = true;
                        }
                        if archive.meta.target != target_triple() {
                            error(
                                "E9007",
                                format!(
                                    "plugin `{}` tlb targets `{}`, expected `{}`",
                                    plugin.alias,
                                    archive.meta.target,
                                    target_triple()
                                ),
                            );
                            failed = true;
                        }
                        Some(archive)
                    }
                    Err(message) => {
                        error(
                            "E9007",
                            format!(
                                "plugin `{}` has an invalid `{}`: {message}",
                                plugin.alias,
                                plugin.tlb.as_deref().unwrap_or("tlb")
                            ),
                        );
                        failed = true;
                        None
                    }
                },
                Err(err) => {
                    error(
                        "E9007",
                        format!(
                            "plugin `{}` cannot read `{}`: {err}",
                            plugin.alias,
                            plugin.tlb.as_deref().unwrap_or("tlb")
                        ),
                    );
                    failed = true;
                    None
                }
            },
            None => None,
        };

        let abi_path = if abi_text.is_empty() {
            tlb_path.clone().unwrap_or_default()
        } else {
            resolve_plugin_path(manifest_dir, &plugin_dirs, &abi_text)
        };
        let abi_source = if abi_text.is_empty() {
            match &tlb_archive {
                Some(archive) => match archive.entry(&format!("{}.tessabi.json", plugin.alias)) {
                    Some(bytes) => String::from_utf8_lossy(bytes).to_string(),
                    None => {
                        error(
                            "E9005",
                            format!(
                                "plugin `{}` tlb archive is missing `{}.tessabi.json`",
                                plugin.alias, plugin.alias
                            ),
                        );
                        failed = true;
                        String::new()
                    }
                },
                None => String::new(),
            }
        } else {
            match fs::read_to_string(&abi_path) {
                Ok(source) => source,
                Err(err) => {
                    error(
                        "E9005",
                        format!("plugin `{}` cannot read `{abi_text}`: {err}", plugin.alias),
                    );
                    failed = true;
                    String::new()
                }
            }
        };
        let contract = if abi_source.is_empty() {
            None
        } else {
            match abi::parse_contract_json(&abi_source) {
                Ok(contract) => Some(contract),
                Err(message) => {
                    error(
                        "E9005",
                        format!(
                            "plugin `{}` has an invalid `.tessabi.json`: {message}",
                            plugin.alias
                        ),
                    );
                    failed = true;
                    None
                }
            }
        };

        let source_path = plugin
            .source
            .as_ref()
            .map(|source| resolve_plugin_path(manifest_dir, &plugin_dirs, source));
        let source_display = source_path
            .as_ref()
            .map(|path| path.to_string_lossy().to_string());

        if let (Some(path), Some(contract)) = (&source_path, &contract) {
            if let Err(message) =
                validate_static_source(path, contract, &plugin.alias, &mut setup.diagnostics)
            {
                let _ = message;
                failed = true;
            }
        } else if mode == PluginMode::Static && plugin.source.is_some() {
            failed = true;
        }

        if mode == PluginMode::Dynamic {
            if let Some(digest) = &plugin.sha256 {
                if digest.len() != 64 || !digest.chars().all(|ch| ch.is_ascii_hexdigit()) {
                    error(
                        "E9004",
                        format!(
                            "plugin `{}` `sha256` must be 64 hexadecimal characters",
                            plugin.alias
                        ),
                    );
                    failed = true;
                }
            }
        }

        // Dynamic builds always materialise the shared library from `source`
        // or `tlb` (v0.6.7); `prepare_plugins` fills `lib_path` after building.
        let lib_path: Option<PathBuf> = None;

        let Some(contract) = contract else {
            continue;
        };
        if contract_has_struct_refs(&contract) {
            error(
                "E9005",
                format!(
                    "plugin `{}` uses a struct reference in an export; v0.3 L2 supports scalars, `&String`, arrays and `Result` only",
                    plugin.alias
                ),
            );
            failed = true;
        }
        if failed {
            continue;
        }
        let abi_display = abi_path.to_string_lossy().to_string();
        setup.specs.push(PluginSpec {
            alias: plugin.alias.clone(),
            mode,
            contract,
            abi_path,
            abi_display,
            source_path,
            source_display,
            tlb_path,
            tlb_display,
            lib_path,
            sha256: plugin.sha256.clone(),
            output: plugin.output.clone().or_else(|| {
                manifest
                    .build
                    .as_ref()
                    .and_then(|build| build.plugin_output.clone())
            }),
            library_version: manifest
                .package_version
                .clone()
                .filter(|version| !version.is_empty())
                .unwrap_or_else(|| "0.0.0".to_string()),
            static_unit: None,
            api_key: api_key(&plugin.alias),
            source_key: source_key(&plugin.alias),
        });
    }
    setup.diagnostics.extend(manifest_errors);
    setup
}

/// Result of loading the dependent plugins of a plugin library build
/// (v0.6.11).
#[derive(Debug, Default)]
pub struct DependencySetup {
    pub specs: Vec<PluginSpec>,
    pub diagnostics: Vec<AbiDiagnostic>,
}

/// Load `[plugins.<alias>]` dependencies of the plugin being built
/// (v0.6.11). With `include_unmarked = true` (standalone plugin library
/// builds) every other entry is a dependency and MUST declare
/// `export = "static" | "dynamic"` (missing/invalid -> `E9008`); host-driven
/// builds only treat entries that declare `export` as dependencies, so a
/// manifest can declare the host plugin and its dependencies side by side.
/// The value becomes the dependency's [`PluginSpec::mode`].
pub fn load_dependencies(
    manifest_dir: &Path,
    manifest: &Manifest,
    manifest_file: &str,
    manifest_source: &str,
    current_alias: &str,
    include_unmarked: bool,
) -> DependencySetup {
    let sections: Vec<abi::PluginSection> = manifest
        .plugins
        .iter()
        .filter(|plugin| plugin.alias != current_alias)
        .filter(|plugin| include_unmarked || plugin.export.is_some())
        .cloned()
        .collect();
    if sections.is_empty() {
        return DependencySetup::default();
    }
    let mut dep_manifest = manifest.clone();
    dep_manifest.plugins = sections.clone();
    let mut setup = load_plugins(
        manifest_dir,
        &dep_manifest,
        manifest_file,
        manifest_source,
        PluginMode::Dynamic,
    );
    for spec in &mut setup.specs {
        let export = sections
            .iter()
            .find(|section| section.alias == spec.alias)
            .and_then(|section| section.export.clone());
        match export.as_deref() {
            Some("static") => spec.mode = PluginMode::Static,
            Some("dynamic") => spec.mode = PluginMode::Dynamic,
            Some(other) => setup.diagnostics.push(AbiDiagnostic::source(
                Diagnostic::error(
                    "E9008",
                    format!(
                        "plugin `{}` `export` must be `static` or `dynamic`, found `{other}`",
                        spec.alias
                    ),
                    Span::default(),
                ),
                manifest_file,
                manifest_source,
            )),
            None => setup.diagnostics.push(AbiDiagnostic::source(
                Diagnostic::error(
                    "E9008",
                    format!(
                        "dependent plugin `{}` of plugin `{current_alias}` is missing `export` (`\"static\"` or `\"dynamic\"`)",
                        spec.alias
                    ),
                    Span::default(),
                ),
                manifest_file,
                manifest_source,
            )),
        }
    }
    DependencySetup {
        specs: setup.specs,
        diagnostics: setup.diagnostics,
    }
}

/// v0.6.11: default dynamic dependency library path relative to the project
/// manifest directory: per-plugin `output` > `[build] plugin-output` >
/// `dist/<alias>/<target>/<alias>.<version>.<ext>`. Shared by the plugin
/// build (bridge string constant) and the host rebuild from `.tlb`.
pub fn dependency_lib_path(
    manifest_dir: &Path,
    spec: &PluginSpec,
    target: &str,
) -> PathBuf {
    let dir = match &spec.output {
        Some(output) => manifest_dir.join(output),
        None => manifest_dir.join("dist").join(&spec.alias).join(target),
    };
    dir.join(format!(
        "{}.{}.{}",
        spec.alias,
        spec.library_version,
        library_ext()
    ))
}

fn validate_static_source(
    path: &Path,
    contract: &Contract,
    alias: &str,
    diagnostics: &mut Vec<AbiDiagnostic>,
) -> Result<(), ()> {
    let display = path.to_string_lossy().to_string();
    if !path.is_file() {
        diagnostics.push(AbiDiagnostic::source(
            Diagnostic::error(
                "E9007",
                format!("plugin `{alias}` source not found: `{display}`"),
                Span::default(),
            ),
            &display,
            "",
        ));
        return Err(());
    }
    let source = match fs::read_to_string(path) {
        Ok(source) => source,
        Err(err) => {
            diagnostics.push(AbiDiagnostic::source(
                Diagnostic::error(
                    "E9007",
                    format!("plugin `{alias}` cannot read source `{display}`: {err}"),
                    Span::default(),
                ),
                &display,
                "",
            ));
            return Err(());
        }
    };
    let (tokens, lex_diagnostics) = crate::lexer::lex(&source);
    let mut parser = crate::parser::Parser::new(tokens, lex_diagnostics);
    let program = parser.parse_program();
    let parse_diagnostics = parser.into_diagnostics();
    if parse_diagnostics
        .iter()
        .any(|item| matches!(item.severity, crate::diagnostic::Severity::Error))
    {
        for item in parse_diagnostics {
            diagnostics.push(AbiDiagnostic::source(
                Diagnostic::error("E9007", item.message, item.span),
                &display,
                &source,
            ));
        }
        return Err(());
    }
    let manifest = contract_manifest(alias, contract);
    let (exports, _structs, abi_diagnostics) =
        abi::validate_lib(&manifest, &program, &display, "", &display, &source);
    let had_errors = !abi_diagnostics.is_empty();
    for item in abi_diagnostics {
        diagnostics.push(AbiDiagnostic::source(
            Diagnostic::error("E9007", item.diagnostic.message, item.diagnostic.span)
                .note("", format!("original code: {}", item.diagnostic.code)),
            &display,
            &source,
        ));
    }
    if had_errors {
        return Err(());
    }
    let mut source_exports: HashMap<String, ExportInfo> = exports
        .into_iter()
        .map(|export| (export.tess_name.clone(), export))
        .collect();
    for expected in &contract.exports {
        let Some(actual) = source_exports.remove(&expected.tess_name) else {
            diagnostics.push(AbiDiagnostic::source(
                Diagnostic::error(
                    "E9007",
                    format!(
                        "plugin `{alias}` source does not export `{}`",
                        expected.tess_name
                    ),
                    Span::default(),
                ),
                &display,
                &source,
            ));
            continue;
        };
        if export_signature(&actual) != export_signature(expected) {
            diagnostics.push(AbiDiagnostic::source(
                Diagnostic::error(
                    "E9007",
                    format!(
                        "plugin `{alias}` export `{}` signature differs from `.tessabi.json`",
                        expected.tess_name
                    ),
                    Span::default(),
                ),
                &display,
                &source,
            ));
        }
    }
    if !source_exports.is_empty() {
        let names: Vec<String> = source_exports.keys().cloned().collect();
        diagnostics.push(AbiDiagnostic::source(
            Diagnostic::error(
                "E9007",
                format!(
                    "plugin `{alias}` source exports {:?} but the contract does not list them",
                    names
                ),
                Span::default(),
            ),
            &display,
            &source,
        ));
    }
    if diagnostics
        .iter()
        .any(|item| item.diagnostic.code == "E9007")
    {
        Err(())
    } else {
        Ok(())
    }
}

/// Build a minimal `Manifest` describing a plugin contract (used for
/// `validate_lib` during dynamic auto-build).
pub fn contract_manifest(alias: &str, contract: &Contract) -> Manifest {
    Manifest {
        package_name: Some(alias.to_string()),
        package_version: Some("0.3.0".to_string()),
        package_plugins_dir: None,
        lib: Some(LibSection {
            kind: "cdylib".to_string(),
            root: Some("source.tess".to_string()),
            abi: Some("c".to_string()),
            abi_version: Some(contract.abi_version),
            exports: contract
                .exports
                .iter()
                .map(|export| ExportEntry {
                    name: export.tess_name.clone(),
                    symbol: Some(export.symbol.clone()),
                    span: Span::default(),
                })
                .collect(),
        }),
        build: None,
        plugins: Vec::new(),
    }
}

fn contract_has_struct_refs(contract: &Contract) -> bool {
    contract.exports.iter().any(|export| {
        export
            .params
            .iter()
            .any(|param| matches!(param.ty, AbiTy::StructRef { .. }))
            || type_has_struct_ref(&export.ret)
    })
}

fn type_has_struct_ref(ty: &AbiTy) -> bool {
    match ty {
        AbiTy::StructRef { .. } => true,
        AbiTy::Slice(inner) | AbiTy::Array(inner) => type_has_struct_ref(inner),
        AbiTy::Result(ok, err) => type_has_struct_ref(ok) || type_has_struct_ref(err),
        _ => false,
    }
}

fn export_signature(export: &ExportInfo) -> String {
    let params: Vec<String> = export
        .params
        .iter()
        .map(|param| abi::tess_type(&param.ty))
        .collect();
    format!("({}) -> {}", params.join(", "), abi::tess_type(&export.ret))
}

// ---------------------------------------------------------------------------
// Synthetic wrapper module (Tess source)
// ---------------------------------------------------------------------------

/// Current host target triple used in `path = ".../{target}/..."`.
///
/// Delegates to [`crate::target::TargetSpec::host_triple`] (v0.6.4); plugin
/// artifacts stay host-scoped while the compiler itself supports `--target`.
pub fn target_triple() -> &'static str {
    crate::target::TargetSpec::host_triple()
}

/// Shared-library extension for the host platform.
pub fn library_ext() -> &'static str {
    if cfg!(windows) {
        "dll"
    } else if cfg!(target_os = "macos") {
        "dylib"
    } else {
        "so"
    }
}

/// Stable module key for the synthetic API module of `alias`.
pub fn api_key(alias: &str) -> String {
    format!("plugin_{alias}_api")
}

/// Stable module key for the static source root of `alias`.
pub fn source_key(alias: &str) -> String {
    format!("plugin_{alias}")
}

/// Name of the compiler-generated C bridge symbol for an export.
pub fn bridge_symbol(alias: &str, function: &str) -> String {
    format!("tess_plugin_{alias}_{function}")
}

/// Canonical Tess name of the synthetic extern declaration.
pub fn extern_name(alias: &str, function: &str) -> String {
    format!("{}::__tess_ffi_{function}", api_key(alias))
}

/// Generate the Tess source for the synthetic API module. Every export gets a
/// wrapper returning `Result<T, Error>` plus an empty-bodied extern function
/// that code generation declares with the bridge C symbol.
pub fn surface_source(contract: &Contract, alias: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "// Generated plugin surface for `{alias}`; do not edit.\n"
    ));
    for export in &contract.exports {
        let params: Vec<String> = export
            .params
            .iter()
            .map(|param| format!("{}: {}", param.name, abi::tess_type(&param.ty)))
            .collect();
        let ok = match &export.ret {
            AbiTy::Result(ok, _) => (**ok).clone(),
            other => other.clone(),
        };
        let ret = format!("Result<{}, Error>", abi::tess_type(&ok));
        let args: Vec<String> = export
            .params
            .iter()
            .map(|param| param.name.clone())
            .collect();
        out.push_str(&format!(
            "pub fn {}({}) -> {} {{\n    return __tess_ffi_{}({});\n}}\n",
            export.tess_name,
            params.join(", "),
            ret,
            export.tess_name,
            args.join(", ")
        ));
        out.push_str(&format!(
            "fn __tess_ffi_{}({}) -> {} {{\n}}\n",
            export.tess_name,
            params.join(", "),
            ret
        ));
    }
    out
}

/// Canonical extern name -> C bridge symbol for the given specs.
pub fn extern_symbols(specs: &[PluginSpec]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for spec in specs {
        for export in &spec.contract.exports {
            map.insert(
                format!("{}::__tess_ffi_{}", spec.api_key, export.tess_name),
                bridge_symbol(&spec.alias, &export.tess_name),
            );
        }
    }
    map
}

/// Parse a source program (single file) for tests and static validation.
pub fn parse_program(source: &str) -> Program {
    let (tokens, diagnostics) = crate::lexer::lex(source);
    let mut parser = crate::parser::Parser::new(tokens, diagnostics);
    parser.parse_program()
}

/// True when `program` declares `name` as a `pub` non-generic free function.
pub fn has_public_fn(program: &Program, name: &str) -> bool {
    program.decls.iter().any(|decl| match decl {
        Decl::Fn(item) => {
            item.name.name == name
                && matches!(item.visibility, crate::ast::Visibility::Public)
                && item.generics.is_none()
        }
        _ => false,
    })
}
