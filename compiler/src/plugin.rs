//! M12: Tess dynamic plugins and source plugins (L2).
//!
//! The compiler turns every plugin export listed in `.tessabi.json` into a
//! synthetic Tess wrapper that returns `Result<T, Error>` and calls a
//! compiler-generated C bridge. The bridge performs ABI marshalling for
//! dynamic plugins (views, handle copy/release, status mapping) and direct
//! calls with a panic guard for static (bundled) plugins.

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
    /// Dynamic library path (explicit `path`, or the auto-build target).
    pub lib_path: Option<PathBuf>,
    /// Optional SHA-256 digest verified before dynamic loading (R1105).
    pub sha256: Option<String>,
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
    for plugin in &manifest.plugins {
        let mut failed = false;
        let mut error = |code: &'static str, message: String| {
            manifest_errors.push(AbiDiagnostic::source(
                Diagnostic::error(code, message, Span::default()),
                manifest_file,
                manifest_source,
            ));
        };

        if plugin.abi.as_deref().unwrap_or("").is_empty() {
            // `parse_manifest` already reports E9005 for the missing field.
            failed = true;
        }
        if mode == PluginMode::Static && plugin.source.is_none() {
            error(
                "E9007",
                format!("plugin `{}` requires `source` in static mode", plugin.alias),
            );
            failed = true;
        }
        if mode == PluginMode::Dynamic && plugin.path.is_none() && plugin.source.is_none() {
            error(
                "E9008",
                format!(
                    "plugin `{}` requires `path` or `source` in dynamic mode",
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

        let abi_path = manifest_dir.join(&abi_text);
        let abi_source = match fs::read_to_string(&abi_path) {
            Ok(source) => source,
            Err(err) => {
                if !abi_text.is_empty() {
                    error(
                        "E9005",
                        format!("plugin `{}` cannot read `{abi_text}`: {err}", plugin.alias),
                    );
                }
                failed = true;
                String::new()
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
            .map(|source| manifest_dir.join(source));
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

        let lib_path = if mode == PluginMode::Dynamic {
            plugin
                .path
                .as_ref()
                .map(|path| manifest_dir.join(expand_plugin_path(path)))
        } else {
            None
        };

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
            lib_path,
            sha256: plugin.sha256.clone(),
            static_unit: None,
            api_key: api_key(&plugin.alias),
            source_key: source_key(&plugin.alias),
        });
    }
    setup.diagnostics.extend(manifest_errors);
    setup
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

/// Current target triple used in `path = ".../{target}/..."`.
pub fn target_triple() -> &'static str {
    if cfg!(all(target_arch = "x86_64", target_os = "windows")) {
        "x86_64-pc-windows-msvc"
    } else if cfg!(all(target_arch = "aarch64", target_os = "macos")) {
        "aarch64-apple-darwin"
    } else if cfg!(all(target_arch = "x86_64", target_os = "linux")) {
        "x86_64-unknown-linux-gnu"
    } else {
        "unknown-unknown-unknown"
    }
}

/// Shared-library extension for the current platform.
pub fn library_ext() -> &'static str {
    if cfg!(windows) {
        "dll"
    } else if cfg!(target_os = "macos") {
        "dylib"
    } else {
        "so"
    }
}

fn expand_plugin_path(path: &str) -> String {
    path.replace("{target}", target_triple())
        .replace("{ext}", library_ext())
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

// ---------------------------------------------------------------------------
// C bridge generation
// ---------------------------------------------------------------------------

fn c_string(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            ch if ch.is_control() => out.push_str(&format!("\\x{:02x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// Generate the C bridge linked into the host executable.
pub fn bridge_source(specs: &[PluginSpec], mode: PluginMode) -> String {
    let mut out = String::new();
    out.push_str("/* Generated by the Tess compiler (v0.3 M12); do not edit. */\n");
    out.push_str("#include <stdint.h>\n");
    out.push_str("#include <stddef.h>\n");
    out.push_str("#include <setjmp.h>\n\n");
    out.push_str("typedef int32_t TessStatus;\n");
    out.push_str("typedef struct TessString TessString;\n");
    out.push_str("typedef struct TessArray TessArray;\n");
    out.push_str(
        "typedef struct TessStrView { const unsigned char *data; int64_t len; } TessStrView;\n",
    );
    out.push_str(
        "typedef struct TessSliceView { const void *data; int64_t len; } TessSliceView;\n\n",
    );
    out.push_str("extern void *tess_abi_result_ok(int64_t payload, int32_t has_payload);\n");
    out.push_str("extern void *tess_abi_result_from_status(int32_t status, const unsigned char *json, int64_t len);\n");
    out.push_str("extern TessStrView tess_plugin_string_view(TessString *s);\n");
    out.push_str("extern TessSliceView tess_plugin_array_view(TessArray *a);\n");
    out.push_str("extern TessString *tess_str_new(const char *data, int64_t len);\n");
    out.push_str("extern void tess_str_release(TessString *s);\n");
    out.push_str("extern TessArray *tess_array_from_view(const void *data, int64_t len, int64_t elem_size, int32_t is_string);\n");
    out.push_str("extern void tess_array_release(TessArray *a);\n");
    out.push_str("extern jmp_buf *tess_ffi_jmp_buffer(void);\n");
    out.push_str("extern void tess_ffi_guard_arm(void);\n");
    out.push_str("extern void tess_ffi_guard_disarm(void);\n");
    out.push_str("extern void *tess_plugin_panic_result(void);\n");
    if mode == PluginMode::Dynamic {
        out.push_str("extern void *tess_plugin_open(const char *alias, const char *path, int64_t abi_version, const char *hash, const char *sha256);\n");
        out.push_str("extern void *tess_plugin_symbol(void *plugin, const char *name);\n");
        out.push_str("extern void *tess_plugin_error_result(void);\n");
        out.push_str("typedef TessStrView (*TessAbiLastErrorFn)(void);\n");
        out.push_str("typedef TessStrView (*TessStringViewFn)(const TessString *);\n");
        out.push_str("typedef void (*TessStringReleaseFn)(TessString *);\n");
        out.push_str("typedef TessSliceView (*TessArrayViewFn)(const TessArray *);\n");
        out.push_str("typedef void (*TessArrayReleaseFn)(TessArray *);\n");
    }
    out.push('\n');

    for spec in specs {
        let handle = format!("tess_plugin_{}_handle", spec.alias);
        let path = spec
            .lib_path
            .as_ref()
            .map(|path| path.to_string_lossy().to_string())
            .unwrap_or_default();
        if mode == PluginMode::Dynamic {
            out.push_str(&format!("static void *{handle} = 0;\n"));
        }
        for export in &spec.contract.exports {
            emit_bridge_function(&mut out, spec, export, mode, handle.as_str(), &path);
        }
        out.push('\n');
    }
    out
}

fn emit_bridge_function(
    out: &mut String,
    spec: &PluginSpec,
    export: &ExportInfo,
    mode: PluginMode,
    handle: &str,
    path: &str,
) {
    let symbol = bridge_symbol(&spec.alias, &export.tess_name);
    let mut params = Vec::new();
    for param in &export.params {
        params.push(format!("{} {}", internal_c_type(&param.ty), param.name));
    }
    let out_ty = out_param_type(&export.ret);
    if let Some(ty) = &out_ty {
        params.push(format!("{ty} *out_ret"));
    }
    out.push_str(&format!("void *{}({}) {{\n", symbol, params.join(", ")));

    match mode {
        PluginMode::Dynamic => {
            let cache = format!("tess_plugin_{}_{}_symbol", spec.alias, export.tess_name);
            out.push_str(&format!("    static void *{cache} = 0;\n"));
            out.push_str(&format!(
                "    if ({handle} == 0) {{ {handle} = tess_plugin_open({}, {}, {}, {}, {}); if ({handle} == 0) return tess_plugin_error_result(); }}\n",
                c_string(&spec.alias),
                c_string(path),
                spec.contract.abi_version,
                c_string(&spec.contract.hash),
                spec.sha256
                    .as_ref()
                    .map(|digest| c_string(digest))
                    .unwrap_or_else(|| "0".to_string())
            ));
            out.push_str(&format!(
                "    if ({cache} == 0) {{ {cache} = tess_plugin_symbol({handle}, {}); if ({cache} == 0) return tess_plugin_error_result(); }}\n",
                c_string(&export.symbol)
            ));
            let mut args = Vec::new();
            for param in &export.params {
                match &param.ty {
                    AbiTy::Bool => args.push(format!("({} ? 1 : 0)", param.name)),
                    AbiTy::Char | AbiTy::Int(_) | AbiTy::Float(_) => args.push(param.name.clone()),
                    AbiTy::StrRef => {
                        out.push_str(&format!(
                            "    TessString *{}_s = {} == 0 ? 0 : *{};\n",
                            param.name, param.name, param.name
                        ));
                        out.push_str(&format!(
                            "    TessStrView {}_view = tess_plugin_string_view({}_s);\n",
                            param.name, param.name
                        ));
                        args.push(format!("{}_view", param.name));
                    }
                    AbiTy::Slice(_) => {
                        out.push_str(&format!(
                            "    TessSliceView {}_view = tess_plugin_array_view({});\n",
                            param.name, param.name
                        ));
                        args.push(format!("{}_view", param.name));
                    }
                    _ => args.push("0".to_string()),
                }
            }
            let cast = format!("((TessStatus (*)({})){cache})", call_signature(export));
            if let Some(ty) = &out_ty {
                out.push_str(&format!("    {ty} out = 0;\n"));
                let call_args = if args.is_empty() {
                    "&out".to_string()
                } else {
                    format!("{}, &out", args.join(", "))
                };
                out.push_str(&format!("    TessStatus status = {cast}({call_args});\n"));
            } else {
                out.push_str(&format!(
                    "    TessStatus status = {cast}({});\n",
                    args.join(", ")
                ));
            }
            out.push_str("    if (status != 0) {\n");
            out.push_str(&format!(
                "        TessAbiLastErrorFn last_error = (TessAbiLastErrorFn)tess_plugin_symbol({handle}, \"tess_abi_last_error\");\n"
            ));
            out.push_str("        TessStrView error = last_error == 0 ? (TessStrView){0, 0} : last_error();\n");
            out.push_str(
                "        return tess_abi_result_from_status(status, error.data, error.len);\n",
            );
            out.push_str("    }\n");
            emit_dynamic_ok_return(out, export, "out");
        }
        PluginMode::Static => {
            let id = spec.static_unit.unwrap_or(0);
            let internal = format!("tess_m{id}_fn_{}", export.tess_name);
            let decl_params: Vec<String> = export
                .params
                .iter()
                .map(|param| internal_c_type(&param.ty))
                .collect();
            let source_result = matches!(export.ret, AbiTy::Result(_, _));
            let source_ret = match &export.ret {
                AbiTy::Unit => "void".to_string(),
                AbiTy::Result(_, _) => "void *".to_string(),
                other => internal_c_type(other),
            };
            out.push_str(&format!(
                "    extern {source_ret} {internal}({});\n",
                decl_params.join(", ")
            ));
            out.push_str("    if (setjmp(*tess_ffi_jmp_buffer()) != 0) {\n        return tess_plugin_panic_result();\n    }\n");
            out.push_str("    tess_ffi_guard_arm();\n");
            let args: Vec<String> = export
                .params
                .iter()
                .map(|param| param.name.clone())
                .collect();
            if source_result {
                out.push_str(&format!(
                    "    void *result = {internal}({});\n",
                    args.join(", ")
                ));
                out.push_str("    tess_ffi_guard_disarm();\n");
                out.push_str("    return result;\n");
            } else {
                match &export.ret {
                    AbiTy::Unit => {
                        out.push_str(&format!("    {internal}({});\n", args.join(", ")));
                        out.push_str("    tess_ffi_guard_disarm();\n");
                        out.push_str("    return tess_abi_result_ok(0, 0);\n");
                    }
                    other => {
                        out.push_str(&format!(
                            "    {} result = {internal}({});\n",
                            internal_c_type(other),
                            args.join(", ")
                        ));
                        out.push_str("    tess_ffi_guard_disarm();\n");
                        out.push_str(&format!(
                            "    return tess_abi_result_ok({}, 1);\n",
                            payload_expression(other, "result")
                        ));
                    }
                }
            }
        }
    }
    out.push_str("}\n");
}

fn call_signature(export: &ExportInfo) -> String {
    let mut sig = Vec::new();
    for param in &export.params {
        sig.push(abi::abi_c_type(&param.ty));
    }
    if let Some(out) = out_param_type(&export.ret) {
        sig.push(format!("{out} *"));
    }
    sig.join(", ")
}

fn out_param_type(ret: &AbiTy) -> Option<String> {
    match ret {
        AbiTy::Unit => None,
        AbiTy::Result(ok, _) => {
            if matches!(ok.as_ref(), AbiTy::Unit) {
                None
            } else {
                Some(abi::abi_c_type(ok))
            }
        }
        other => Some(abi::abi_c_type(other)),
    }
}

fn internal_c_type(ty: &AbiTy) -> String {
    match ty {
        AbiTy::StrOwned | AbiTy::Array(_) | AbiTy::Result(_, _) => "void *".to_string(),
        other => abi::internal_c_type(other),
    }
}

fn payload_expression(ty: &AbiTy, value: &str) -> String {
    match ty {
        AbiTy::Bool | AbiTy::Char | AbiTy::Int(_) => format!("(int64_t)({value})"),
        AbiTy::Float(crate::ty::FloatTy::F32) => format!("(int64_t)(*(uint32_t *)&{value})"),
        AbiTy::Float(crate::ty::FloatTy::F64) => format!("(int64_t)(*(uint64_t *)&{value})"),
        AbiTy::StrOwned | AbiTy::Array(_) | AbiTy::Slice(_) | AbiTy::StrRef => {
            format!("(int64_t)(intptr_t)({value})")
        }
        _ => format!("(int64_t)({value})"),
    }
}

fn emit_dynamic_ok_return(out: &mut String, export: &ExportInfo, value: &str) {
    match &export.ret {
        AbiTy::Unit => {
            out.push_str("    return tess_abi_result_ok(0, 0);\n");
        }
        AbiTy::Result(ok, _) => match ok.as_ref() {
            AbiTy::Unit => out.push_str("    return tess_abi_result_ok(0, 0);\n"),
            AbiTy::StrOwned => {
                out.push_str("    TessStringViewFn view = (TessStringViewFn)tess_plugin_symbol(plugin, \"tess_abi_string_view\");\n");
                out.push_str("    TessStringReleaseFn release = (TessStringReleaseFn)tess_plugin_symbol(plugin, \"tess_abi_string_release\");\n");
                out.push_str(&format!(
                    "    TessStrView copy_view = view == 0 ? (TessStrView){{0, 0}} : view({value});\n"
                ));
                out.push_str("    TessString *copy = tess_str_new((const char *)copy_view.data, copy_view.len);\n");
                out.push_str(&format!("    if (release != 0) release({value});\n"));
                out.push_str("    return tess_abi_result_ok((int64_t)(intptr_t)copy, 1);\n");
            }
            AbiTy::Array(elem) => {
                let (elem_size, is_string) = abi::slice_elem(elem);
                out.push_str("    TessArrayViewFn view = (TessArrayViewFn)tess_plugin_symbol(plugin, \"tess_abi_array_view\");\n");
                out.push_str("    TessArrayReleaseFn release = (TessArrayReleaseFn)tess_plugin_symbol(plugin, \"tess_abi_array_release\");\n");
                out.push_str(&format!(
                    "    TessSliceView copy_view = view == 0 ? (TessSliceView){{0, 0}} : view({value});\n"
                ));
                out.push_str(&format!(
                    "    TessArray *copy = tess_array_from_view(copy_view.data, copy_view.len, {elem_size}, {is_string});\n"
                ));
                out.push_str(&format!("    if (release != 0) release({value});\n"));
                out.push_str("    return tess_abi_result_ok((int64_t)(intptr_t)copy, 1);\n");
            }
            other => {
                out.push_str(&format!(
                    "    return tess_abi_result_ok({}, 1);\n",
                    payload_expression(other, value)
                ));
            }
        },
        other => {
            out.push_str(&format!(
                "    return tess_abi_result_ok({}, 1);\n",
                payload_expression(other, value)
            ));
        }
    }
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
