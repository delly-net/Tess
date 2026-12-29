//! Command-line driver for the `tessrc` binary.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use crate::abi;
use crate::check::TypeTable;
use crate::codegen::{self, BuildError, CodegenOptions};
use crate::diagnostic::Severity;
use crate::{check_source, dap, doc, fmt, json, module};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Entry point used by the `tessrc` binary.
pub fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => ExitCode::from(code),
        Err(message) => {
            eprintln!("tessrc: {message}");
            ExitCode::from(2)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Subcommand {
    Check,
    Build,
    Run,
    Test,
    Fmt,
    Doc,
    Dap,
    Abi,
    Stdlib,
    BuildRuntime,
    Link,
    Res,
    Targets,
}

impl Subcommand {
    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "check" => Subcommand::Check,
            "build" => Subcommand::Build,
            "run" => Subcommand::Run,
            "test" => Subcommand::Test,
            "fmt" => Subcommand::Fmt,
            "doc" => Subcommand::Doc,
            "dap" => Subcommand::Dap,
            "abi" => Subcommand::Abi,
            "stdlib" => Subcommand::Stdlib,
            "build-runtime" => Subcommand::BuildRuntime,
            "link" => Subcommand::Link,
            "res" => Subcommand::Res,
            "targets" => Subcommand::Targets,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Subcommand::Check => "check",
            Subcommand::Build => "build",
            Subcommand::Run => "run",
            Subcommand::Test => "test",
            Subcommand::Fmt => "fmt",
            Subcommand::Doc => "doc",
            Subcommand::Dap => "dap",
            Subcommand::Abi => "abi",
            Subcommand::Stdlib => "stdlib",
            Subcommand::BuildRuntime => "build-runtime",
            Subcommand::Link => "link",
            Subcommand::Res => "res",
            Subcommand::Targets => "targets",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TestFormat {
    Tap,
    Json,
}

impl TestFormat {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "tap" | "text" => Ok(TestFormat::Tap),
            "json" | "jsonl" => Ok(TestFormat::Json),
            other => Err(format!("unknown test format `{other}`")),
        }
    }
}

#[derive(Debug, Default)]
struct Options {
    json: bool,
    syntax_only: bool,
    emit_asm: bool,
    emit_mir: bool,
    emit_mb: bool,
    emit_obj: bool,
    no_link: bool,
    rebuild_runtime: bool,
    debug: bool,
    json_errors: bool,
    check: bool,
    lib: bool,
    manifest: Option<PathBuf>,
    library: Option<PathBuf>,
    output: Option<PathBuf>,
    format: Option<String>,
    link_args: Vec<String>,
    link_objects: Vec<PathBuf>,
    program_args: Vec<String>,
    stdlib_dirs: Vec<String>,
    plugin_mode: Option<String>,
    target: Option<String>,
    entry: Option<String>,
    print_map: bool,
    shared: bool,
    exports: Vec<String>,
    allow_imports: Vec<crate::link::ImportAllow>,
}

fn run(args: &[String]) -> Result<u8, String> {
    let mut options = Options::default();
    let mut command: Option<Subcommand> = None;
    let mut paths: Vec<String> = Vec::new();
    let mut index = 0;
    let mut after_separator = false;

    while index < args.len() {
        let arg = args[index].as_str();

        if after_separator {
            options.program_args.push(arg.to_string());
            index += 1;
            continue;
        }

        match arg {
            "-h" | "--help" => {
                print_help();
                return Ok(0);
            }
            "-V" | "--version" => {
                println!("tessrc {VERSION} (M0-M24)");
                return Ok(0);
            }
            "--diagnostics" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--diagnostics`".to_string())?;
                options.json = parse_diagnostics_format(value)?;
            }
            _ if arg.starts_with("--diagnostics=") => {
                options.json = parse_diagnostics_format(&arg["--diagnostics=".len()..])?;
            }
            "--syntax-only" => options.syntax_only = true,
            "--emit-llvm" | "--llvm-only" => {
                eprintln!(
                    "tessrc: LLVM output was removed in v0.5; use `--emit-mir` or `--emit-asm`"
                );
                return Ok(2);
            }
            "--emit-asm" => options.emit_asm = true,
            "--emit-mir" => options.emit_mir = true,
            "--emit-mb" => options.emit_mb = true,
            "--emit-obj" => options.emit_obj = true,
            "--no-link" => options.no_link = true,
            "--rebuild-runtime" => options.rebuild_runtime = true,
            "--entry" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--entry`".to_string())?;
                options.entry = Some(value.clone());
            }
            _ if arg.starts_with("--entry=") => {
                options.entry = Some(arg["--entry=".len()..].to_string());
            }
            "--print-map" => options.print_map = true,
            "--shared" => options.shared = true,
            "--export" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--export`".to_string())?;
                options.exports.push(value.clone());
            }
            _ if arg.starts_with("--export=") => {
                options
                    .exports
                    .push(arg["--export=".len()..].to_string());
            }
            "--allow-import" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--allow-import`".to_string())?;
                options
                    .allow_imports
                    .push(crate::link::ImportAllow::system(value.clone()));
            }
            _ if arg.starts_with("--allow-import=") => {
                options
                    .allow_imports
                    .push(crate::link::ImportAllow::system(
                        arg["--allow-import=".len()..].to_string(),
                    ));
            }
            "--allow-import-from" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--allow-import-from`".to_string())?;
                options
                    .allow_imports
                    .push(parse_import_allow_from(value)?);
            }
            _ if arg.starts_with("--allow-import-from=") => {
                options
                    .allow_imports
                    .push(parse_import_allow_from(&arg["--allow-import-from=".len()..])?);
            }
            "--target" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--target`".to_string())?;
                options.target = Some(value.clone());
            }
            _ if arg.starts_with("--target=") => {
                options.target = Some(arg["--target=".len()..].to_string());
            }
            "--debug" => options.debug = true,
            "--json-errors" => options.json_errors = true,
            "--check" => options.check = true,
            "--lib" => options.lib = true,
            "--manifest" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--manifest`".to_string())?;
                options.manifest = Some(PathBuf::from(value));
            }
            _ if arg.starts_with("--manifest=") => {
                options.manifest = Some(PathBuf::from(&arg["--manifest=".len()..]));
            }
            "--plugin-mode" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--plugin-mode`".to_string())?;
                options.plugin_mode = Some(value.clone());
            }
            _ if arg.starts_with("--plugin-mode=") => {
                options.plugin_mode = Some(arg["--plugin-mode=".len()..].to_string());
            }
            "--library" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--library`".to_string())?;
                options.library = Some(PathBuf::from(value));
            }
            _ if arg.starts_with("--library=") => {
                options.library = Some(PathBuf::from(&arg["--library=".len()..]));
            }
            "--format" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--format`".to_string())?;
                options.format = Some(value.clone());
            }
            _ if arg.starts_with("--format=") => {
                options.format = Some(arg["--format=".len()..].to_string());
            }
            "-o" | "--output" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `-o/--output`".to_string())?;
                options.output = Some(PathBuf::from(value));
            }
            _ if arg.starts_with("--output=") => {
                options.output = Some(PathBuf::from(&arg["--output=".len()..]));
            }
            "--stdlib-dir" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--stdlib-dir`".to_string())?;
                options.stdlib_dirs.push(value.clone());
            }
            _ if arg.starts_with("--stdlib-dir=") => {
                options
                    .stdlib_dirs
                    .push(arg["--stdlib-dir=".len()..].to_string());
            }
            "--link-arg" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--link-arg`".to_string())?;
                options.link_args.push(value.clone());
            }
            _ if arg.starts_with("--link-arg=") => {
                options
                    .link_args
                    .push(arg["--link-arg=".len()..].to_string());
            }
            "--link-object" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for `--link-object`".to_string())?;
                options.link_objects.push(PathBuf::from(value));
            }
            _ if arg.starts_with("--link-object=") => {
                options
                    .link_objects
                    .push(PathBuf::from(&arg["--link-object=".len()..]));
            }
            "--" => after_separator = true,
            _ if arg.starts_with('-') => {
                return Err(format!("unknown option `{arg}`"));
            }
            _ => {
                if command.is_none() {
                    if let Some(parsed) = Subcommand::parse(arg) {
                        command = Some(parsed);
                    } else {
                        paths.push(arg.to_string());
                    }
                } else {
                    paths.push(arg.to_string());
                }
            }
        }
        index += 1;
    }

    let command = command.unwrap_or(Subcommand::Check);
    if let Some(mode) = options.plugin_mode.as_deref() {
        if !matches!(command, Subcommand::Build | Subcommand::Run) {
            return Err("`--plugin-mode` is only accepted by `build` and `run`".to_string());
        }
        if crate::plugin::PluginMode::parse(mode).is_none() {
            return Err(format!(
                "`--plugin-mode` must be `dynamic` or `static`, found `{mode}`"
            ));
        }
    }
    let lib_build = options.lib && matches!(command, Subcommand::Check | Subcommand::Build);
    if paths.is_empty()
        && command != Subcommand::Dap
        && command != Subcommand::Stdlib
        && command != Subcommand::BuildRuntime
        && command != Subcommand::Targets
        && !lib_build
    {
        return Err(format!(
            "missing input file or directory (usage: tessrc {} <path>...)",
            command.name()
        ));
    }

    match command {
        Subcommand::Check => run_check(&paths, &options),
        Subcommand::Build => run_build(&paths, &options),
        Subcommand::Run => run_run(&paths, &options),
        Subcommand::Test => run_test(&paths, &options),
        Subcommand::Fmt => run_fmt(&paths, &options),
        Subcommand::Doc => run_doc(&paths, &options),
        Subcommand::Dap => run_dap(&paths, &options),
        Subcommand::Abi => run_abi(&paths, &options),
        Subcommand::Stdlib => run_stdlib(&paths, &options),
        Subcommand::BuildRuntime => run_build_runtime(&options),
        Subcommand::Link => run_link(&paths, &options),
        Subcommand::Res => run_res(&paths, &options),
        Subcommand::Targets => run_targets(),
    }
}

struct CheckedProgram {
    loaded: module::Loaded,
    table: TypeTable,
    plugins: PluginContext,
}

#[derive(Debug, Default)]
struct PluginContext {
    mode: Option<crate::plugin::PluginMode>,
    specs: Vec<crate::plugin::PluginSpec>,
    externs: HashMap<String, String>,
    manifest_dir: Option<PathBuf>,
    manifest: Option<abi::Manifest>,
    manifest_file: String,
    manifest_source: String,
}

fn stdlib_roots(options: &Options) -> Result<module::StdlibRoots, String> {
    let env_value = if options.stdlib_dirs.is_empty() {
        env::var("TESS_STDLIB").ok()
    } else {
        None
    };
    module::prepare_stdlib_roots(&options.stdlib_dirs, env_value)
}

fn has_diagnostic_error(diagnostics: &[module::ModuleDiagnostic]) -> bool {
    diagnostics
        .iter()
        .any(|entry| matches!(entry.diagnostic.severity, Severity::Error))
}

fn dedup_module_diagnostics(
    diagnostics: Vec<module::ModuleDiagnostic>,
) -> Vec<module::ModuleDiagnostic> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for entry in diagnostics {
        let d = &entry.diagnostic;
        let key = (
            entry.unit,
            d.span.start.line,
            d.span.start.column,
            d.span.end.line,
            d.span.end.column,
            d.code,
            d.message.clone(),
        );
        if seen.insert(key) {
            out.push(entry);
        }
    }
    out
}

fn print_module_diagnostics(
    diagnostics: &[module::ModuleDiagnostic],
    graph: &module::ModuleGraph,
    json: bool,
) -> usize {
    let mut errors = 0usize;
    for unit in &graph.units {
        for entry in diagnostics.iter().filter(|entry| entry.unit == unit.id) {
            if matches!(entry.diagnostic.severity, Severity::Error) {
                errors += 1;
            }
            if json {
                println!("{}", entry.diagnostic.to_json(&unit.display));
            } else {
                print!(
                    "{}",
                    entry.diagnostic.render_human(&unit.display, &unit.source)
                );
            }
        }
    }
    errors
}

/// Load a graph, run the checker over the lowered program, and map every
/// diagnostic back to its source file.
fn analyze_loaded(
    loaded: module::Loaded,
    externs: &std::collections::HashSet<String>,
) -> (module::Loaded, TypeTable, Vec<module::ModuleDiagnostic>) {
    let mut diagnostics = dedup_module_diagnostics(loaded.diagnostics.clone());
    let mut table = TypeTable::default();
    if !has_diagnostic_error(&diagnostics) {
        let (semantic, typed) =
            crate::check::check_program_typed_with(&loaded.graph.lowered, externs);
        table = typed;
        let mut mapped: Vec<module::ModuleDiagnostic> = semantic
            .into_iter()
            .map(|diagnostic| loaded.graph.map_lowered_diagnostic(diagnostic))
            .collect();
        diagnostics.append(&mut mapped);
        diagnostics = dedup_module_diagnostics(diagnostics);
        diagnostics.sort_by_key(|entry| {
            (
                entry.unit,
                entry.diagnostic.span.start.line,
                entry.diagnostic.span.start.column,
                entry.diagnostic.code,
            )
        });
    }
    (loaded, table, diagnostics)
}

struct LoadedPlugins {
    ctx: PluginContext,
    defs: Vec<module::PluginModuleDef>,
    failed: bool,
}

fn load_plugin_defs(options: &Options) -> Result<LoadedPlugins, String> {
    let mut ctx = PluginContext::default();
    let mut defs: Vec<module::PluginModuleDef> = Vec::new();
    let mut failed = false;
    if let Some((manifest_path, manifest_source, manifest_dir)) = host_manifest(options)? {
        let manifest_display = manifest_path.to_string_lossy().to_string();
        let (manifest, manifest_diagnostics) =
            abi::parse_manifest(&manifest_source, &manifest_display);
        let Some(manifest) = manifest else {
            return Ok(LoadedPlugins {
                ctx,
                defs,
                failed: true,
            });
        };
        if !manifest_diagnostics.is_empty() {
            print_abi_diagnostics(&manifest_diagnostics, options.json);
            return Ok(LoadedPlugins {
                ctx,
                defs,
                failed: true,
            });
        }
        // v0.6.23: keep the manifest on the context even without `[plugins]`
        // so `[build] copy` works for ordinary builds and runs.
        ctx.manifest_dir = Some(manifest_dir.clone());
        ctx.manifest = Some(manifest.clone());
        ctx.manifest_file = manifest_display.clone();
        ctx.manifest_source = manifest_source.clone();
        if !manifest.plugins.is_empty() {
            let mode = crate::plugin::resolve_mode(options.plugin_mode.as_deref(), &manifest)?;
            // v0.6.12: a plugin that references a dependency with
            // `export = "dynamic"` must itself be compiled in `dynamic` mode;
            // static builds cannot bundle a dynamically linked dependency.
            if mode == crate::plugin::PluginMode::Static {
                if let Some(dep) = manifest
                    .plugins
                    .iter()
                    .find(|plugin| plugin.export.as_deref() == Some("dynamic"))
                {
                    return Err(crate::plugin::dynamic_dependency_static_error(
                        None,
                        &dep.alias,
                        "dynamic",
                    ));
                }
            }
            let mut setup = crate::plugin::load_plugins(
                &manifest_dir,
                &manifest,
                &manifest_display,
                &manifest_source,
                mode,
            );
            if print_abi_diagnostics(&setup.diagnostics, options.json) > 0 {
                failed = true;
            }
            ctx.mode = Some(mode);
            let mut extra_specs: Vec<crate::plugin::PluginSpec> = Vec::new();
            let mut seen_dep_aliases: std::collections::HashSet<String> = setup
                .specs
                .iter()
                .map(|spec| spec.alias.clone())
                .collect();
            for spec in &mut setup.specs {
                let mut static_path: Option<PathBuf> = None;
                let mut static_display: Option<String> = None;
                if mode == crate::plugin::PluginMode::Static {
                    if spec.source_path.is_some() {
                        static_path = spec.source_path.clone();
                        static_display = spec.source_display.clone();
                    } else if let Some(tlb_path) = &spec.tlb_path {
                        // v0.6.6: single-file (static) builds unpack every
                        // packaged `.tess` source from the `.tlb` archive and
                        // compile them together with the host module graph.
                        let bytes = fs::read(tlb_path).map_err(|err| {
                            format!("cannot read {}: {err}", tlb_path.display())
                        })?;
                        let archive = crate::tlb::unpack_tlb(&bytes)?;
                        // v0.6.12: a plugin whose archive embeds a dependency
                        // with `export = "dynamic"` must be compiled in
                        // `dynamic` mode; static builds cannot materialise it.
                        if let Some(dep) = archive
                            .meta
                            .deps
                            .iter()
                            .find(|dep| dep.export != "static")
                        {
                            return Err(crate::plugin::dynamic_dependency_static_error(
                                Some(&spec.alias),
                                &dep.alias,
                                &dep.export,
                            ));
                        }
                        let extract_dir = manifest_dir.join("dist").join(&spec.alias).join("src");
                        let entry = crate::tlb::extract_sources(&archive, &extract_dir)?;
                        static_display = Some(entry.to_string_lossy().to_string());
                        static_path = Some(entry);
                        // v0.6.11: register the plugin's embedded dependencies
                        // so the unpacked source can `import plugin::<dep>`.
                        for dep in archive.meta.deps.clone() {
                            if !seen_dep_aliases.insert(dep.alias.clone()) {
                                continue;
                            }
                            let contract_entry = format!(
                                "{}{}/{}.tessabi.json",
                                crate::tlb::TLB_DEPS_PREFIX,
                                dep.alias,
                                dep.alias
                            );
                            let Some(contract_bytes) = archive.entry(&contract_entry) else {
                                return Err(format!(
                                    "E9007: `{contract_entry}` is missing from `{}`",
                                    tlb_path.display()
                                ));
                            };
                            let contract_text =
                                std::str::from_utf8(contract_bytes).map_err(|_| {
                                    format!("E9007: `{contract_entry}` is not UTF-8")
                                })?;
                            let dep_contract = abi::parse_contract_json(contract_text).map_err(
                                |message| format!("E9007: `{contract_entry}`: {message}"),
                            )?;
                            let rel = dep
                                .entry
                                .strip_prefix(crate::tlb::TLB_SRC_PREFIX)
                                .unwrap_or(&dep.entry);
                            let physical = extract_dir.join(rel);
                            defs.push(module::PluginModuleDef {
                                alias: dep.alias.clone(),
                                surface_source: crate::plugin::surface_source(
                                    &dep_contract,
                                    &dep.alias,
                                ),
                                static_source: Some(physical),
                                static_display: None,
                            });
                            extra_specs.push(derived_plugin_spec(
                                &dep.alias,
                                crate::plugin::PluginMode::Static,
                                dep_contract,
                                None,
                                None,
                                None,
                                &manifest,
                            ));
                        }
                    }
                }
                defs.push(module::PluginModuleDef {
                    alias: spec.alias.clone(),
                    surface_source: crate::plugin::surface_source(&spec.contract, &spec.alias),
                    static_source: static_path,
                    static_display,
                });
            }
            ctx.specs = setup.specs;
            ctx.specs.extend(extra_specs);
        } else if options.plugin_mode.is_some() {
            return Err(format!(
                "E4020: `--plugin-mode` requires `[plugins.<alias>]` entries in `{manifest_display}`"
            ));
        }
    } else if options.plugin_mode.is_some() {
        return Err(
            "E4020: `--plugin-mode` requires a `tess.toml` manifest declaring `[plugins.<alias>]`"
                .to_string(),
        );
    }
    Ok(LoadedPlugins { ctx, defs, failed })
}

fn load_and_check(
    path: &Path,
    options: &Options,
    roots: &module::StdlibRoots,
) -> Result<Option<CheckedProgram>, String> {
    let LoadedPlugins {
        mut ctx,
        defs,
        failed,
    } = load_plugin_defs(options)?;
    if failed {
        return Ok(None);
    }
    let (loaded, ids) = module::load_graph_with_plugins(path, roots, &defs)?;
    for spec in &mut ctx.specs {
        if let Some(key) = ids.api_keys.get(&spec.alias) {
            spec.api_key = key.clone();
        }
        if let Some(key) = ids.source_keys.get(&spec.alias) {
            spec.source_key = key.clone();
        }
        spec.static_unit = ids.source.get(&spec.alias).copied();
    }
    ctx.externs = crate::plugin::extern_symbols(&ctx.specs);
    let extern_set: std::collections::HashSet<String> = ctx.externs.keys().cloned().collect();
    let (loaded, table, diagnostics) = analyze_loaded(loaded, &extern_set);
    let errors = print_module_diagnostics(&diagnostics, &loaded.graph, options.json);
    if errors > 0 {
        return Ok(None);
    }
    Ok(Some(CheckedProgram {
        loaded,
        table,
        plugins: ctx,
    }))
}

/// Locate the host manifest for non-`--lib` commands. `--manifest` is
/// explicit and must exist; otherwise `./tess.toml` is used when present.
fn host_manifest(options: &Options) -> Result<Option<(PathBuf, String, PathBuf)>, String> {
    let path = options
        .manifest
        .clone()
        .unwrap_or_else(|| PathBuf::from("tess.toml"));
    if !path.is_file() {
        if options.manifest.is_some() {
            return Err(format!("manifest not found: {}", path.display()));
        }
        return Ok(None);
    }
    let source = fs::read_to_string(&path)
        .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    let dir = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    Ok(Some((path, source, dir)))
}

/// v0.6.23: `[build] copy` entries of a parsed manifest.
fn manifest_copy_entries(manifest: &abi::Manifest) -> &[abi::CopyEntry] {
    manifest
        .build
        .as_ref()
        .map(|build| build.copy.as_slice())
        .unwrap_or(&[])
}

/// v0.6.23: check every `[build] copy` source before any artifact is written,
/// so a bad manifest never leaves a half-built output behind.
fn validate_copy_entries(manifest_dir: &Path, manifest: &abi::Manifest) -> Result<(), String> {
    for entry in manifest_copy_entries(manifest) {
        let source = manifest_dir.join(&entry.from);
        if !source.is_file() {
            return Err(format!(
                "E9007: `[build] copy` source `{}` not found or not a regular file",
                entry.from
            ));
        }
    }
    Ok(())
}

/// v0.6.23: copy the `[build] copy` files into `output_dir` after a
/// successful build. `to` is a complete relative file path under the output
/// directory; parent directories are created on demand.
fn apply_copy_entries(
    manifest_dir: &Path,
    manifest: &abi::Manifest,
    output_dir: &Path,
) -> Result<(), String> {
    for entry in manifest_copy_entries(manifest) {
        let source = manifest_dir.join(&entry.from);
        if !source.is_file() {
            return Err(format!(
                "E9007: `[build] copy` source `{}` not found or not a regular file",
                entry.from
            ));
        }
        let destination = output_dir.join(&entry.to);
        if same_source_path(&source, &destination) {
            // Already in place (e.g. `run` with `to` equal to `from`).
            continue;
        }
        if let Some(parent) = destination.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|err| {
                    format!(
                        "E9007: cannot create {} for `[build] copy`: {err}",
                        parent.display()
                    )
                })?;
            }
        }
        fs::copy(&source, &destination).map_err(|err| {
            format!(
                "E9007: cannot copy `{}` to `{}`: {err}",
                entry.from, entry.to
            )
        })?;
        println!("copied {} -> {}", entry.from, entry.to);
    }
    Ok(())
}

/// v0.6.23: validate `[build] copy` for a host build/run when a manifest was
/// loaded (`None` means no manifest, nothing to do).
fn validate_checked_copy(checked: &CheckedProgram) -> Result<(), String> {
    match (
        checked.plugins.manifest_dir.as_deref(),
        checked.plugins.manifest.as_ref(),
    ) {
        (Some(dir), Some(manifest)) => validate_copy_entries(dir, manifest),
        _ => Ok(()),
    }
}

/// v0.6.23: apply `[build] copy` for a host build/run; returns `Ok(())` when
/// no manifest was loaded.
fn apply_checked_copy(checked: &CheckedProgram, output_dir: &Path) -> Result<(), String> {
    match (
        checked.plugins.manifest_dir.as_deref(),
        checked.plugins.manifest.as_ref(),
    ) {
        (Some(dir), Some(manifest)) => apply_copy_entries(dir, manifest, output_dir),
        _ => Ok(()),
    }
}

fn run_check(paths: &[String], options: &Options) -> Result<u8, String> {
    if options.lib {
        return run_check_lib(options);
    }
    let files = collect_tess_files(paths)?;
    if files.is_empty() {
        return Err("no `.tess` files found".to_string());
    }

    let roots = if options.syntax_only {
        module::StdlibRoots::default()
    } else {
        stdlib_roots(options)?
    };

    let mut error_count = 0usize;
    let mut printed: std::collections::HashSet<(String, u32, u32, u32, u32, &'static str, String)> =
        std::collections::HashSet::new();

    let plugin_load = if options.syntax_only {
        LoadedPlugins {
            ctx: PluginContext::default(),
            defs: Vec::new(),
            failed: false,
        }
    } else {
        load_plugin_defs(options)?
    };
    if plugin_load.failed {
        return Ok(1);
    }
    let mut plugin_ctx = plugin_load.ctx;
    let plugin_defs = plugin_load.defs;
    let mut plugin_ids: Option<module::PluginModuleIds> = None;

    for file in &files {
        let display = file.to_string_lossy().to_string();
        let source = match fs::read_to_string(file) {
            Ok(source) => source,
            Err(err) => {
                eprintln!("tessrc: cannot read {display}: {err}");
                error_count += 1;
                continue;
            }
        };

        if options.syntax_only {
            let outcome = check_source(&source);
            error_count += print_diagnostics(&outcome.diagnostics, &display, &source, options.json);
            continue;
        }

        let (loaded, ids) = match module::load_graph_with_plugins(file, &roots, &plugin_defs) {
            Ok(result) => result,
            Err(message) => {
                eprintln!("tessrc: {message}");
                error_count += 1;
                continue;
            }
        };
        if plugin_ids.is_none() {
            for spec in &mut plugin_ctx.specs {
                if let Some(key) = ids.api_keys.get(&spec.alias) {
                    spec.api_key = key.clone();
                }
                if let Some(key) = ids.source_keys.get(&spec.alias) {
                    spec.source_key = key.clone();
                }
                spec.static_unit = ids.source.get(&spec.alias).copied();
            }
            plugin_ctx.externs = crate::plugin::extern_symbols(&plugin_ctx.specs);
            plugin_ids = Some(ids);
        }
        let extern_set: std::collections::HashSet<String> =
            plugin_ctx.externs.keys().cloned().collect();
        let (loaded, _table, diagnostics) = analyze_loaded(loaded, &extern_set);
        for entry in diagnostics {
            let d = &entry.diagnostic;
            let unit = loaded.graph.unit(entry.unit);
            let key = (
                unit.display.clone(),
                d.span.start.line,
                d.span.start.column,
                d.span.end.line,
                d.span.end.column,
                d.code,
                d.message.clone(),
            );
            if !printed.insert(key) {
                continue;
            }
            if matches!(d.severity, Severity::Error) {
                error_count += 1;
            }
            if options.json {
                println!("{}", d.to_json(&unit.display));
            } else {
                print!("{}", d.render_human(&unit.display, &unit.source));
            }
        }
    }

    if !options.json {
        if error_count == 0 {
            println!("checked {} file(s): no errors", files.len());
        } else {
            eprintln!("checked {} file(s): {} error(s)", files.len(), error_count);
        }
    }

    Ok(if error_count == 0 { 0 } else { 1 })
}

/// Collect every non-stdlib source file in a plugin's module graph, with
/// paths relative to the entry file's directory (v0.6.6 `.tlb` packaging).
fn collect_plugin_sources(
    graph: &module::ModuleGraph,
    entry: &Path,
) -> Vec<(String, String)> {
    let entry_dir = entry.parent().unwrap_or_else(|| Path::new("")).to_path_buf();
    let entry_name = entry
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "source.tess".to_string());
    let mut sources: Vec<(String, String)> = Vec::new();
    for unit in &graph.units {
        if unit.stdlib_root.is_some() || unit.physical.as_os_str().is_empty() {
            continue;
        }
        let relative = unit
            .physical
            .strip_prefix(&entry_dir)
            .ok()
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|| {
                unit.physical
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_default()
            });
        if relative.is_empty() || relative.starts_with("../") || relative.contains("..") {
            continue;
        }
        if sources.iter().any(|(existing, _)| existing == &relative) {
            continue;
        }
        sources.push((relative, unit.source.clone()));
    }
    if !sources.iter().any(|(relative, _)| relative == &entry_name) {
        if let Ok(text) = fs::read_to_string(entry) {
            sources.push((entry_name, text));
        }
    }
    sources.sort_by(|left, right| left.0.cmp(&right.0));
    sources
}

/// Collect `extern [ "library" ] fn` declarations from the `.tess` sources
/// packaged in a `.tlb` archive (v0.6.9). Dynamic plugin rebuilds from a
/// prebuilt archive have no module graph AST, so the packaged sources supply
/// the linker import allowlist (mirrors the bootstrap `tessc`).
fn extern_imports_from_tlb_sources(archive: &crate::tlb::TlbArchive) -> Vec<crate::ast::ExternImport> {
    let mut imports: Vec<crate::ast::ExternImport> = Vec::new();
    for (name, bytes) in &archive.entries {
        if !name.starts_with(crate::tlb::TLB_SRC_PREFIX) || !name.ends_with(".tess") {
            continue;
        }
        let Ok(text) = std::str::from_utf8(bytes) else {
            continue;
        };
        let (tokens, lex_diagnostics) = crate::lexer::lex(text);
        let mut parser = crate::parser::Parser::new(tokens, lex_diagnostics);
        let program = parser.parse_program();
        imports.extend(program.extern_imports());
    }
    imports.sort_by(|left, right| {
        left.symbol
            .cmp(&right.symbol)
            .then_with(|| left.library.cmp(&right.library))
    });
    imports.dedup();
    imports
}

/// Relative path of a `.tlb` file for reference records (forward slashes).
fn tlb_reference_path(manifest_dir: &Path, path: &Path) -> String {
    path.strip_prefix(manifest_dir)
        .ok()
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|| {
            path.file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default()
        })
}

/// True when the root AST declares a non-extern `main` function.
fn program_has_main(program: &crate::ast::Program) -> bool {
    program.decls.iter().any(|decl| match decl {
        crate::ast::Decl::Fn(function) => {
            function.name.name == "main" && !function.is_extern
        }
        _ => false,
    })
}

fn normalize_lexical_path(path: &Path) -> String {
    let mut text = path.to_string_lossy().replace('\\', "/");
    while let Some(rest) = text.strip_prefix("./") {
        text = rest.to_string();
    }
    text
}

fn same_source_path(input: &Path, declared: &Path) -> bool {
    match (fs::canonicalize(input), fs::canonicalize(declared)) {
        (Ok(left), Ok(right)) => left == right,
        _ => normalize_lexical_path(input) == normalize_lexical_path(declared),
    }
}

/// Output path for a standalone plugin library build: `<stem>.tlb` next to the
/// source file, or the explicit `-o` file/directory.
fn standalone_tlb_output_path(source_path: &Path, options: &Options) -> PathBuf {
    let stem = source_path
        .file_stem()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "plugin".to_string());
    let default = source_path.with_file_name(format!("{stem}.tlb"));
    let Some(output) = &options.output else {
        return default;
    };
    let text = output.to_string_lossy();
    if text.ends_with(".tlb") {
        return output.clone();
    }
    if output.is_dir() || text.ends_with('/') || text.ends_with('\\') {
        return output.join(format!("{stem}.tlb"));
    }
    PathBuf::from(format!("{text}.tlb"))
}

/// Reference records for `.tlb` archives listed by other `[plugins.*]` items.
fn manifest_tlb_references(
    manifest: &abi::Manifest,
    manifest_dir: &Path,
    exclude_alias: &str,
) -> Vec<crate::tlb::TlbReference> {
    let mut references = Vec::new();
    for plugin in &manifest.plugins {
        if plugin.alias == exclude_alias {
            continue;
        }
        let Some(tlb_rel) = plugin.tlb.as_deref() else {
            continue;
        };
        let tlb_path = crate::plugin::resolve_plugin_path(
            manifest_dir,
            &crate::plugin::manifest_plugin_dirs(manifest_dir, manifest),
            tlb_rel,
        );
        let hash = fs::read(&tlb_path)
            .ok()
            .and_then(|bytes| crate::tlb::unpack_tlb(&bytes).ok())
            .map(|archive| archive.meta.hash)
            .unwrap_or_default();
        references.push(crate::tlb::TlbReference {
            alias: plugin.alias.clone(),
            path: tlb_rel.to_string(),
            hash,
        });
    }
    references
}

/// v0.6.11: dependency bundle prepared for a plugin library build.
struct PluginDepBundle {
    specs: Vec<crate::plugin::PluginSpec>,
    defs: Vec<module::PluginModuleDef>,
    /// Extra `.tlb` entries (`deps/<alias>/plugin.mb`, contract, `bridge.s`).
    entries: Vec<(String, Vec<u8>)>,
    deps_meta: Vec<crate::tlb::TlbDep>,
    /// Source root directory per static dependency (for `src/` remapping).
    static_roots: Vec<(String, PathBuf)>,
    diagnostics: Vec<abi::AbiDiagnostic>,
}

fn plugin_version(manifest: &abi::Manifest) -> String {
    manifest
        .package_version
        .clone()
        .filter(|version| !version.is_empty())
        .unwrap_or_else(|| "0.0.0".to_string())
}

fn manifest_plugin_output(manifest: &abi::Manifest, alias: &str) -> Option<String> {
    let section = manifest.plugins.iter().find(|plugin| plugin.alias == alias);
    section
        .and_then(|plugin| plugin.output.clone())
        .or_else(|| {
            manifest
                .build
                .as_ref()
                .and_then(|build| build.plugin_output.clone())
        })
}

fn derived_dep_lib_path(
    manifest_dir: &Path,
    manifest: &abi::Manifest,
    alias: &str,
    target: &str,
) -> PathBuf {
    let path = match manifest_plugin_output(manifest, alias) {
        Some(output) => manifest_dir.join(output),
        None => manifest_dir.join("dist").join(alias).join(target),
    };
    path.join(format!(
        "{}.{}.{}",
        alias,
        plugin_version(manifest),
        crate::plugin::library_ext()
    ))
}

fn derived_plugin_spec(
    alias: &str,
    mode: crate::plugin::PluginMode,
    contract: abi::Contract,
    tlb_path: Option<PathBuf>,
    source_path: Option<PathBuf>,
    lib_path: Option<PathBuf>,
    manifest: &abi::Manifest,
) -> crate::plugin::PluginSpec {
    let abi_display = tlb_path
        .as_ref()
        .or(source_path.as_ref())
        .map(|path| path.to_string_lossy().to_string())
        .unwrap_or_else(|| alias.to_string());
    crate::plugin::PluginSpec {
        alias: alias.to_string(),
        mode,
        contract,
        abi_path: tlb_path.clone().unwrap_or_default(),
        abi_display,
        source_display: source_path
            .as_ref()
            .map(|path| path.to_string_lossy().to_string()),
        source_path,
        tlb_display: tlb_path
            .as_ref()
            .map(|path| path.to_string_lossy().to_string()),
        tlb_path,
        lib_path,
        sha256: None,
        output: manifest_plugin_output(manifest, alias),
        library_version: plugin_version(manifest),
        static_unit: None,
        api_key: crate::plugin::api_key(alias),
        source_key: crate::plugin::source_key(alias),
    }
}

/// Compile a single source-only plugin to its `plugin.mb` bytes and contract
/// JSON (used when a `dynamic` dependency is declared by `source` without a
/// prebuilt `.tlb`).
fn compile_dependency_mb_from_source(
    source_path: &Path,
    contract: &abi::Contract,
    alias: &str,
    roots: &module::StdlibRoots,
    target: &str,
) -> Result<(Vec<u8>, Vec<u8>, String), String> {
    let loaded = module::load_graph(source_path, roots)?;
    let (loaded, table, diagnostics) = analyze_loaded(loaded, &std::collections::HashSet::new());
    if has_diagnostic_error(&diagnostics) {
        return Err(format!(
            "E9007: dependency plugin `{alias}` source has errors"
        ));
    }
    let display = source_path.to_string_lossy().to_string();
    let source = fs::read_to_string(source_path)
        .map_err(|err| format!("cannot read {display}: {err}"))?;
    let manifest = crate::plugin::contract_manifest(alias, contract);
    let (exports, structs, abi_diagnostics) = abi::validate_lib(
        &manifest,
        &loaded.graph.lowered,
        &display,
        &source,
        &display,
        &source,
    );
    if !abi_diagnostics.is_empty() {
        return Err(format!(
            "E9007: dependency plugin `{alias}` does not match its contract"
        ));
    }
    let artifacts = abi::generate_artifacts(&manifest, exports, structs);
    let module = crate::cdylib::lower_cdylib_mir(&loaded.graph.lowered, &table, &artifacts, target)
        .map_err(|error| match error {
            BuildError::Diagnostics(_) => {
                format!("E9007: dependency plugin `{alias}` failed to lower")
            }
            BuildError::Message(message) => message,
        })?;
    let rendered = module.render();
    let mb = crate::mir::binary::encode(&rendered);
    Ok((
        mb,
        artifacts.manifest_json.into_bytes(),
        artifacts.hash,
    ))
}

/// v0.6.11: resolve every `[plugins.*]` entry other than `current_alias` as
/// a dependency (`export = "static"` merges sources; `export = "dynamic"`
/// embeds `plugin.mb` + contract).
fn load_plugin_dependency_bundle(
    manifest: &abi::Manifest,
    manifest_dir: &Path,
    manifest_file: &str,
    manifest_source: &str,
    current_alias: &str,
    roots: &module::StdlibRoots,
    target: &str,
    include_unmarked: bool,
) -> Result<PluginDepBundle, String> {
    let setup = crate::plugin::load_dependencies(
        manifest_dir,
        manifest,
        manifest_file,
        manifest_source,
        current_alias,
        include_unmarked,
    );
    let mut bundle = PluginDepBundle {
        specs: Vec::new(),
        defs: Vec::new(),
        entries: Vec::new(),
        deps_meta: Vec::new(),
        static_roots: Vec::new(),
        diagnostics: setup.diagnostics,
    };
    if !bundle.diagnostics.is_empty() {
        return Ok(bundle);
    }
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    seen.insert(current_alias.to_string());
    let plugin_dirs = crate::plugin::manifest_plugin_dirs(manifest_dir, manifest);
    for mut spec in setup.specs {
        if !seen.insert(spec.alias.clone()) {
            continue;
        }
        let alias = spec.alias.clone();
        let export = spec.mode.as_str().to_string();
        let contract_display = spec.abi_display.clone();
        if let Some(tlb_path) = spec.tlb_path.clone() {
            let bytes = fs::read(&tlb_path)
                .map_err(|err| format!("cannot read {}: {err}", tlb_path.display()))?;
            let archive = crate::tlb::unpack_tlb(&bytes)?;
            let hash = spec.contract.hash.clone();
            if spec.mode == crate::plugin::PluginMode::Static {
                // v0.6.14: strip a leading `.` so extracted paths match the
                // loader's normalized module physical paths (used to remap
                // dependency sibling sources under `deps/<alias>/`).
                let extract_dir = clean_manifest_path(
                    &manifest_dir
                        .join("dist")
                        .join(current_alias)
                        .join("deps")
                        .join(&alias)
                        .join("src"),
                );
                let entry_path = crate::tlb::extract_sources(&archive, &extract_dir)?;
                bundle
                    .static_roots
                    .push((alias.clone(), extract_dir.clone()));
                let dep_contract_entry = format!(
                    "{}{}/{}.tessabi.json",
                    crate::tlb::TLB_DEPS_PREFIX,
                    alias,
                    alias
                );
                if let Some(contract_bytes) = archive.entry(&format!("{alias}.tessabi.json")) {
                    bundle
                        .entries
                        .push((dep_contract_entry, contract_bytes.to_vec()));
                }
                let entry_rel = archive
                    .meta
                    .entry
                    .strip_prefix(crate::tlb::TLB_SRC_PREFIX)
                    .unwrap_or(&archive.meta.entry)
                    .to_string();
                bundle.deps_meta.push(crate::tlb::TlbDep {
                    alias: alias.clone(),
                    export: export.clone(),
                    hash: hash.clone(),
                    entry: format!("{}{}/{}", crate::tlb::TLB_SRC_PREFIX, format!("deps/{alias}"), entry_rel),
                });
                bundle.defs.push(module::PluginModuleDef {
                    alias: alias.clone(),
                    surface_source: crate::plugin::surface_source(&spec.contract, &alias),
                    static_source: Some(entry_path),
                    static_display: Some(extract_dir.to_string_lossy().to_string()),
                });
                // Inherit the dependency's own embedded dependencies so the
                // extracted tree and merged metadata stay self-contained.
                for inherited in archive.meta.deps.clone() {
                    if !seen.insert(inherited.alias.clone()) {
                        continue;
                    }
                    let contract_entry = format!(
                        "{}{}/{}.tessabi.json",
                        crate::tlb::TLB_DEPS_PREFIX,
                        inherited.alias,
                        inherited.alias
                    );
                    let Some(contract_bytes) = archive.entry(&contract_entry) else {
                        continue;
                    };
                    let Ok(contract_text) = std::str::from_utf8(contract_bytes) else {
                        continue;
                    };
                    let Ok(inherited_contract) = abi::parse_contract_json(contract_text) else {
                        continue;
                    };
                    let (mut meta, def) = if inherited.export == "static" {
                        let stripped = inherited
                            .entry
                            .strip_prefix(crate::tlb::TLB_SRC_PREFIX)
                            .unwrap_or(&inherited.entry)
                            .to_string();
                        let physical = extract_dir.join(&stripped);
                        let rewritten_entry = format!(
                            "{}{}/{}",
                            crate::tlb::TLB_SRC_PREFIX,
                            format!("deps/{alias}"),
                            stripped
                        );
                        let mut adjusted = inherited.clone();
                        adjusted.entry = rewritten_entry;
                        let def = module::PluginModuleDef {
                            alias: inherited.alias.clone(),
                            surface_source: crate::plugin::surface_source(
                                &inherited_contract,
                                &inherited.alias,
                            ),
                            static_source: Some(physical),
                            static_display: Some(extract_dir.to_string_lossy().to_string()),
                        };
                        bundle.entries.push((
                            contract_entry.clone(),
                            contract_bytes.to_vec(),
                        ));
                        (adjusted, def)
                    } else {
                        (
                            inherited.clone(),
                            module::PluginModuleDef {
                                alias: inherited.alias.clone(),
                                surface_source: crate::plugin::surface_source(
                                    &inherited_contract,
                                    &inherited.alias,
                                ),
                                static_source: None,
                                static_display: None,
                            },
                        )
                    };
                    meta.hash = inherited.hash.clone();
                    let lib_path = if meta.export == "dynamic" {
                        Some(derived_dep_lib_path(manifest_dir, manifest, &inherited.alias, target))
                    } else {
                        None
                    };
                    bundle.specs.push(derived_plugin_spec(
                        &inherited.alias,
                        if meta.export == "static" {
                            crate::plugin::PluginMode::Static
                        } else {
                            crate::plugin::PluginMode::Dynamic
                        },
                        inherited_contract,
                        archive.entry(&format!(
                            "{}{}/{}.tessabi.json",
                            crate::tlb::TLB_DEPS_PREFIX,
                            inherited.alias,
                            inherited.alias
                        ))
                        .map(|_| tlb_path.clone()),
                        None,
                        lib_path,
                        manifest,
                    ));
                    bundle.defs.push(def);
                    if meta.export == "dynamic" {
                        if let Some(mb) = archive.entry(&format!(
                            "{}{}/plugin.mb",
                            crate::tlb::TLB_DEPS_PREFIX,
                            inherited.alias
                        )) {
                            bundle.entries.push((
                                format!("{}{}/plugin.mb", crate::tlb::TLB_DEPS_PREFIX, inherited.alias),
                                mb.to_vec(),
                            ));
                        }
                        if let Some(cbytes) = archive.entry(&contract_entry) {
                            bundle.entries.push((contract_entry.clone(), cbytes.to_vec()));
                        }
                        if let Some(asm) = archive.entry(&format!(
                            "{}{}/bridge.s",
                            crate::tlb::TLB_DEPS_PREFIX,
                            inherited.alias
                        )) {
                            bundle.entries.push((
                                format!("{}{}/bridge.s", crate::tlb::TLB_DEPS_PREFIX, inherited.alias),
                                asm.to_vec(),
                            ));
                        }
                    }
                    bundle.deps_meta.push(meta);
                }
            } else {
                let mb = archive
                    .entry(crate::tlb::TLB_MB)
                    .ok_or_else(|| format!("E9007: plugin `{alias}` tlb is missing `plugin.mb`"))?;
                let contract_entry = format!("{alias}.tessabi.json");
                let Some(contract_bytes) = archive.entry(&contract_entry) else {
                    return Err(format!(
                        "E9007: plugin `{alias}` tlb is missing `{contract_entry}`"
                    ));
                };
                let dep_prefix = format!("{}{}/", crate::tlb::TLB_DEPS_PREFIX, alias);
                bundle.entries.push((
                    format!("{dep_prefix}plugin.mb"),
                    mb.to_vec(),
                ));
                bundle
                    .entries
                    .push((format!("{dep_prefix}{alias}.tessabi.json"), contract_bytes.to_vec()));
                if let Some(asm) = archive.entry(crate::tlb::TLB_BRIDGE) {
                    bundle
                        .entries
                        .push((format!("{dep_prefix}bridge.s"), asm.to_vec()));
                }
                for (name, data) in &archive.entries {
                    if name.starts_with(crate::tlb::TLB_DEPS_PREFIX)
                        && !name.starts_with(&dep_prefix)
                    {
                        bundle.entries.push((name.clone(), data.clone()));
                    }
                }
                for inherited in &archive.meta.deps {
                    if !bundle
                        .deps_meta
                        .iter()
                        .any(|existing| existing.alias == inherited.alias)
                        && inherited.alias != alias
                    {
                        bundle.deps_meta.push(inherited.clone());
                    }
                }
                bundle.deps_meta.push(crate::tlb::TlbDep {
                    alias: alias.clone(),
                    export: export.clone(),
                    hash: hash.clone(),
                    entry: String::new(),
                });
                bundle.defs.push(module::PluginModuleDef {
                    alias: alias.clone(),
                    surface_source: crate::plugin::surface_source(&spec.contract, &alias),
                    static_source: None,
                    static_display: None,
                });
                spec.lib_path = Some(derived_dep_lib_path(manifest_dir, manifest, &alias, target));
            }
        } else if let Some(source_path) = spec.source_path.clone() {
            if spec.mode == crate::plugin::PluginMode::Static {
                let source_path = clean_manifest_path(&source_path);
                let dep_dir = source_path
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| clean_manifest_path(manifest_dir));
                let entry_name = source_path
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| "source.tess".to_string());
                bundle.deps_meta.push(crate::tlb::TlbDep {
                    alias: alias.clone(),
                    export: export.clone(),
                    hash: spec.contract.hash.clone(),
                    entry: format!(
                        "{}{}/{entry_name}",
                        crate::tlb::TLB_SRC_PREFIX,
                        format!("deps/{alias}")
                    ),
                });
                bundle.defs.push(module::PluginModuleDef {
                    alias: alias.clone(),
                    surface_source: crate::plugin::surface_source(&spec.contract, &alias),
                    static_source: Some(source_path.clone()),
                    static_display: Some(dep_dir.to_string_lossy().to_string()),
                });
                bundle.static_roots.push((alias.clone(), dep_dir.clone()));
                let abi_rel = manifest
                    .plugins
                    .iter()
                    .find(|plugin| plugin.alias == alias)
                    .and_then(|plugin| plugin.abi.clone());
                if let Some(abi_rel) = abi_rel {
                    let abi_path =
                        crate::plugin::resolve_plugin_path(manifest_dir, &plugin_dirs, &abi_rel);
                    if let Ok(contract_bytes) = fs::read(abi_path) {
                        bundle.entries.push((
                            format!(
                                "{}{}/{}.tessabi.json",
                                crate::tlb::TLB_DEPS_PREFIX,
                                alias,
                                alias
                            ),
                            contract_bytes,
                        ));
                    }
                }
            } else {
                let (mb, contract_json, hash) = compile_dependency_mb_from_source(
                    &source_path,
                    &spec.contract,
                    &alias,
                    roots,
                    target,
                )
                .map_err(|message| {
                    if message.starts_with("E") {
                        message
                    } else {
                        format!("E9007: dependency plugin `{alias}`: {message}")
                    }
                })?;
                let _ = &contract_display;
                spec.contract.hash = hash.clone();
                let dep_prefix = format!("{}{}/", crate::tlb::TLB_DEPS_PREFIX, alias);
                bundle.entries.push((format!("{dep_prefix}plugin.mb"), mb));
                bundle.entries.push((
                    format!("{dep_prefix}{alias}.tessabi.json"),
                    contract_json,
                ));
                bundle.deps_meta.push(crate::tlb::TlbDep {
                    alias: alias.clone(),
                    export: export.clone(),
                    hash,
                    entry: String::new(),
                });
                bundle.defs.push(module::PluginModuleDef {
                    alias: alias.clone(),
                    surface_source: crate::plugin::surface_source(&spec.contract, &alias),
                    static_source: None,
                    static_display: None,
                });
                spec.lib_path = Some(derived_dep_lib_path(manifest_dir, manifest, &alias, target));
            }
        } else {
            return Err(format!(
                "E9008: dependent plugin `{alias}` requires `source` or `tlb`"
            ));
        }
        bundle.specs.push(spec);
    }
    Ok(bundle)
}

/// Extend [`collect_plugin_sources`] with dependent-plugin source roots:
/// Remove leading `.` components so paths derived from a `.` manifest
/// directory compare equal to the module loader's normalized physical paths.
fn clean_manifest_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        if matches!(component, std::path::Component::CurDir) {
            continue;
        }
        out.push(component.as_os_str());
    }
    out
}

/// Extend [`collect_plugin_sources`] with dependent-plugin source roots:
/// files under a dependency root are packaged below `deps/<alias>/`.
fn collect_plugin_sources_with_deps(
    graph: &module::ModuleGraph,
    entry: &Path,
    dep_roots: &[(String, PathBuf)],
) -> Vec<(String, String)> {
    let entry_dir = entry.parent().unwrap_or_else(|| Path::new("")).to_path_buf();
    let entry_name = entry
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "source.tess".to_string());
    let mut sources: Vec<(String, String)> = Vec::new();
    for unit in &graph.units {
        if unit.stdlib_root.is_some() || unit.physical.as_os_str().is_empty() {
            continue;
        }
        let mut key: Option<String> = unit
            .physical
            .strip_prefix(&entry_dir)
            .ok()
            .map(|path| path.to_string_lossy().replace('\\', "/"));
        if key.is_none() {
            for (alias, dir) in dep_roots {
                if let Ok(relative) = unit.physical.strip_prefix(dir) {
                    let rel = relative.to_string_lossy().replace('\\', "/");
                    if !rel.is_empty() && !rel.contains("..") {
                        key = Some(format!("deps/{alias}/{rel}"));
                        break;
                    }
                }
            }
        }
        if key.is_none()
            && !dep_roots
                .iter()
                .any(|(_, dir)| unit.physical.starts_with(dir))
        {
            key = unit
                .physical
                .file_name()
                .map(|name| name.to_string_lossy().to_string());
        }
        let key = key.unwrap_or_default();
        if key.is_empty() || key.starts_with("../") || key.contains("..") {
            continue;
        }
        if sources.iter().any(|(existing, _)| existing == &key) {
            continue;
        }
        sources.push((key, unit.source.clone()));
    }
    if !sources.iter().any(|(relative, _)| relative == &entry_name) {
        if let Ok(text) = fs::read_to_string(entry) {
            sources.push((entry_name, text));
        }
    }
    sources.sort_by(|left, right| left.0.cmp(&right.0));
    sources
}

/// v0.6.7: manifest-driven standalone plugin library build. When `build
/// --plugin-mode=dynamic <file.tess>` names a declared plugin `source` or the
/// `[lib] root`, compile only `<stem>.tlb` next to the source (no `main`
/// required, no `dist/` shared library). Returns `None` when the input is an
/// ordinary host program.
fn try_build_plugin_library(
    source_path: &Path,
    options: &Options,
) -> Result<Option<u8>, String> {
    let manifest_path = options
        .manifest
        .clone()
        .unwrap_or_else(|| PathBuf::from("tess.toml"));
    if !manifest_path.is_file() {
        if options.plugin_mode.is_some() {
            return Err(
                "E4020: `--plugin-mode` requires a `tess.toml` manifest declaring `[plugins.<alias>]`"
                    .to_string(),
            );
        }
        return Ok(None);
    }
    let manifest_display = manifest_path.to_string_lossy().to_string();
    let manifest_source = fs::read_to_string(&manifest_path)
        .map_err(|err| format!("cannot read {manifest_display}: {err}"))?;
    let (manifest, manifest_diagnostics) =
        abi::parse_manifest(&manifest_source, &manifest_display);
    let Some(manifest) = manifest else {
        return Ok(None);
    };
    if !manifest_diagnostics.is_empty() {
        // Let the regular build path report manifest diagnostics once.
        return Ok(None);
    }
    let manifest_dir = manifest_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let mode = crate::plugin::resolve_mode(options.plugin_mode.as_deref(), &manifest)?;

    let mut matched_plugin: Option<&abi::PluginSection> = None;
    let plugin_dirs = crate::plugin::manifest_plugin_dirs(&manifest_dir, &manifest);
    for plugin in &manifest.plugins {
        if let Some(rel) = &plugin.source {
            let resolved = crate::plugin::resolve_plugin_path(&manifest_dir, &plugin_dirs, rel);
            if same_source_path(source_path, &resolved)
                || same_source_path(source_path, &manifest_dir.join(rel))
            {
                matched_plugin = Some(plugin);
            }
        }
    }
    if let Some(plugin) = matched_plugin {
        // v0.6.22: standalone plugin library builds accept both `dynamic` and
        // `static`; static builds still reject `export = "dynamic"` deps.
        let status = build_plugin_library_from_source(
            source_path,
            options,
            plugin,
            &manifest,
            &manifest_dir,
            &manifest_display,
            &manifest_source,
            mode,
        )?;
        return Ok(Some(status));
    }

    if let Some(root) = manifest.lib.as_ref().and_then(|lib| lib.root.as_deref()) {
        if same_source_path(source_path, &manifest_dir.join(root)) {
            let status = build_plugin_library_from_lib(source_path, options, mode)?;
            return Ok(Some(status));
        }
    }

    if options.plugin_mode.is_some() && manifest.plugins.is_empty() {
        return Err(format!(
            "E4020: `--plugin-mode` requires `[plugins.<alias>]` entries in `{manifest_display}`"
        ));
    }
    Ok(None)
}

fn build_plugin_library_from_source(
    source_path: &Path,
    options: &Options,
    plugin: &abi::PluginSection,
    manifest: &abi::Manifest,
    manifest_dir: &Path,
    manifest_display: &str,
    manifest_source: &str,
    mode: crate::plugin::PluginMode,
) -> Result<u8, String> {
    // v0.6.23: reject missing `[build] copy` sources before compiling.
    validate_copy_entries(manifest_dir, manifest)?;
    // v0.6.22: a static standalone build cannot bundle a dependency declared
    // `export = "dynamic"` (mirrors the self-hosted `plugin_setup` check).
    if mode == crate::plugin::PluginMode::Static {
        if let Some(dep) = manifest.plugins.iter().find(|entry| {
            entry.alias != plugin.alias && entry.export.as_deref() == Some("dynamic")
        }) {
            return Err(crate::plugin::dynamic_dependency_static_error(
                None,
                &dep.alias,
                "dynamic",
            ));
        }
    }
    let setup = crate::plugin::load_plugins(
        manifest_dir,
        manifest,
        manifest_display,
        manifest_source,
        mode,
    );
    if print_abi_diagnostics(&setup.diagnostics, options.json) > 0 {
        return Ok(1);
    }
    let Some(spec) = setup
        .specs
        .iter()
        .find(|spec| spec.alias == plugin.alias)
    else {
        return Err(format!(
            "E4020: plugin `{}` has no loaded contract for standalone build",
            plugin.alias
        ));
    };
    let roots = stdlib_roots(options)?;
    let target = crate::plugin::target_triple();
    let alias = spec.alias.clone();
    let mut bundle = load_plugin_dependency_bundle(
        manifest,
        manifest_dir,
        manifest_display,
        manifest_source,
        &alias,
        &roots,
        target,
        false,
    )?;
    if print_abi_diagnostics(&bundle.diagnostics, options.json) > 0 {
        return Ok(1);
    }
    let (loaded, ids) = module::load_graph_with_plugins(source_path, &roots, &bundle.defs)?;
    // v0.6.11: an undeclared `import plugin::<dep>` of a manifest entry that
    // omitted `export` reports E9008 (missing dependency export mode).
    let unexported: Vec<String> = manifest
        .plugins
        .iter()
        .filter(|plugin| plugin.alias != alias && plugin.export.is_none())
        .map(|plugin| plugin.alias.clone())
        .collect();
    if let Some(diag) = loaded.diagnostics.iter().find(|entry| {
        entry.diagnostic.code == "E9005"
            && unexported
                .iter()
                .any(|name| entry.diagnostic.message.contains(&format!("`{name}`")))
    }) {
        let missing = unexported
            .iter()
            .find(|name| diag.diagnostic.message.contains(&format!("`{name}`")))
            .map(String::as_str)
            .unwrap_or("?");
        let message = format!(
            "dependent plugin `{missing}` of plugin `{alias}` is missing `export` (`\"static\"` or `\"dynamic\"`)"
        );
        let display = source_path.to_string_lossy().to_string();
        let extra = abi::AbiDiagnostic::source(
            crate::diagnostic::Diagnostic::error("E9008", message, diag.diagnostic.span),
            &display,
            "",
        );
        if print_abi_diagnostics(&[extra], options.json) > 0 {
            return Ok(1);
        }
    }
    for dep in &mut bundle.specs {
        if let Some(key) = ids.api_keys.get(&dep.alias) {
            dep.api_key = key.clone();
        }
        if let Some(key) = ids.source_keys.get(&dep.alias) {
            dep.source_key = key.clone();
        }
        dep.static_unit = ids.source.get(&dep.alias).copied();
    }
    let externs = crate::plugin::extern_symbols(&bundle.specs);
    let extern_set: std::collections::HashSet<String> = externs.keys().cloned().collect();
    let (loaded, table, diagnostics) = analyze_loaded(loaded, &extern_set);
    if print_module_diagnostics(&diagnostics, &loaded.graph, options.json) > 0 {
        return Ok(1);
    }
    let source_display = source_path.to_string_lossy().to_string();
    let source_text = fs::read_to_string(source_path)
        .map_err(|err| format!("cannot read {source_display}: {err}"))?;
    let contract_manifest = crate::plugin::contract_manifest(&spec.alias, &spec.contract);
    let (exports, structs, abi_diagnostics) = abi::validate_lib(
        &contract_manifest,
        &loaded.graph.lowered,
        &source_display,
        &source_text,
        &source_display,
        &source_text,
    );
    if print_abi_diagnostics(&abi_diagnostics, options.json) > 0 {
        return Ok(1);
    }
    let artifacts = abi::generate_artifacts(&contract_manifest, exports, structs);
    let plugin_build = if bundle.specs.is_empty() {
        None
    } else {
        Some(crate::bridge::PluginBuild {
            mode,
            specs: bundle.specs.clone(),
        })
    };
    let (module, extra_asm) = match crate::cdylib::lower_cdylib_mir_with_plugins(
        &loaded.graph.lowered,
        &table,
        &artifacts,
        target,
        &externs,
        plugin_build.as_ref(),
    ) {
        Ok(result) => result,
        Err(BuildError::Diagnostics(diagnostics)) => {
            let mapped = diagnostics
                .into_iter()
                .map(|diagnostic| loaded.graph.map_lowered_diagnostic(diagnostic))
                .collect::<Vec<_>>();
            print_module_diagnostics(&mapped, &loaded.graph, options.json);
            return Ok(1);
        }
        Err(BuildError::Message(message)) => return Err(message),
    };
    let rendered = module.render();
    let mb_bytes = crate::mir::binary::encode(&rendered);
    let sources = collect_plugin_sources_with_deps(
        &loaded.graph,
        source_path,
        &bundle.static_roots,
    );
    let entry_rel = source_path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "source.tess".to_string());
    let references = manifest_tlb_references(manifest, manifest_dir, &spec.alias);
    let mut extra_entries = bundle.entries.clone();
    if !extra_asm.is_empty() {
        extra_entries.push((crate::tlb::TLB_BRIDGE.to_string(), extra_asm.into_bytes()));
    }
    let tlb_bytes = crate::tlb::pack_tlb_deps(
        &spec.alias,
        target,
        &entry_rel,
        artifacts.abi_version,
        &artifacts.hash,
        artifacts.manifest_json.as_bytes(),
        artifacts.header.as_bytes(),
        &mb_bytes,
        &sources,
        &references,
        &bundle.deps_meta,
        &extra_entries,
    )?;
    let out_path = standalone_tlb_output_path(source_path, options);
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("cannot create {}: {err}", parent.display()))?;
        }
    }
    fs::write(&out_path, &tlb_bytes)
        .map_err(|err| format!("cannot write {}: {err}", out_path.display()))?;
    println!("built {}", out_path.display());
    let copy_dir = out_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    apply_copy_entries(manifest_dir, manifest, &copy_dir)?;
    Ok(0)
}

fn build_plugin_library_from_lib(
    source_path: &Path,
    options: &Options,
    mode: crate::plugin::PluginMode,
) -> Result<u8, String> {
    // v0.6.14: `[lib] root` standalone builds resolve `[plugins.<alias>]`
    // dependencies exactly like `[plugins.<alias>] source` builds: static
    // dependencies merge their source into the module graph, dynamic ones
    // embed `plugin.mb` + contract + `bridge.s`.
    let manifest_path = default_manifest(options);
    let manifest_display = manifest_path.to_string_lossy().to_string();
    let manifest_source = fs::read_to_string(&manifest_path)
        .map_err(|err| format!("cannot read {manifest_display}: {err}"))?;
    let (manifest, manifest_diagnostics) =
        abi::parse_manifest(&manifest_source, &manifest_display);
    if print_abi_diagnostics(&manifest_diagnostics, options.json) > 0 {
        return Ok(1);
    }
    let Some(manifest) = manifest else {
        return Err(format!("invalid manifest: {manifest_display}"));
    };
    let manifest_dir = manifest_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let roots = stdlib_roots(options)?;
    let target = crate::plugin::target_triple();
    let package_alias = manifest.package_name.clone().unwrap_or_default();
    // v0.6.22: a static standalone build cannot bundle a dependency declared
    // `export = "dynamic"` (mirrors the self-hosted `plugin_setup` check).
    if mode == crate::plugin::PluginMode::Static {
        if let Some(dep) = manifest.plugins.iter().find(|entry| {
            entry.alias != package_alias && entry.export.as_deref() == Some("dynamic")
        }) {
            return Err(crate::plugin::dynamic_dependency_static_error(
                None,
                &dep.alias,
                "dynamic",
            ));
        }
    }
    let mut bundle = load_plugin_dependency_bundle(
        &manifest,
        &manifest_dir,
        &manifest_display,
        &manifest_source,
        &package_alias,
        &roots,
        target,
        false,
    )?;
    if print_abi_diagnostics(&bundle.diagnostics, options.json) > 0 {
        return Ok(1);
    }
    let (project, diagnostics) = load_lib_project_with_plugins(options, Some(&mut bundle))?;
    validate_copy_entries(&project.manifest_dir, &project.manifest)?;
    // v0.6.11 mirror: importing a manifest entry that omitted `export` reports
    // E9008 (missing dependency export mode) instead of E9005.
    let unexported: Vec<String> = manifest
        .plugins
        .iter()
        .filter(|plugin| plugin.alias != package_alias && plugin.export.is_none())
        .map(|plugin| plugin.alias.clone())
        .collect();
    let source_display = source_path.to_string_lossy().to_string();
    if let Some(diag) = diagnostics.iter().find(|entry| {
        entry.diagnostic.code == "E9005"
            && unexported
                .iter()
                .any(|name| entry.diagnostic.message.contains(&format!("`{name}`")))
    }) {
        let missing = unexported
            .iter()
            .find(|name| diag.diagnostic.message.contains(&format!("`{name}`")))
            .map(String::as_str)
            .unwrap_or("?");
        let message = format!(
            "dependent plugin `{missing}` of plugin `{package_alias}` is missing `export` (`\"static\"` or `\"dynamic\"`)"
        );
        let extra = abi::AbiDiagnostic::source(
            crate::diagnostic::Diagnostic::error("E9008", message, diag.diagnostic.span),
            &source_display,
            "",
        );
        if print_abi_diagnostics(&[extra], options.json) > 0 {
            return Ok(1);
        }
    }
    if print_abi_diagnostics(&diagnostics, options.json) > 0 {
        return Ok(1);
    }
    let artifacts = abi::generate_artifacts(
        &project.manifest,
        project.exports.clone(),
        project.structs.clone(),
    );
    let externs = crate::plugin::extern_symbols(&bundle.specs);
    let plugin_build = if bundle.specs.is_empty() {
        None
    } else {
        Some(crate::bridge::PluginBuild {
            mode,
            specs: bundle.specs.clone(),
        })
    };
    let (module, extra_asm) = match crate::cdylib::lower_cdylib_mir_with_plugins(
        &project.program,
        &project.table,
        &artifacts,
        target,
        &externs,
        plugin_build.as_ref(),
    ) {
        Ok(result) => result,
        Err(BuildError::Diagnostics(diagnostics)) => {
            print_diagnostics(
                &diagnostics,
                &project.source_path.to_string_lossy(),
                &project.source,
                options.json,
            );
            return Ok(1);
        }
        Err(BuildError::Message(message)) => return Err(message),
    };
    let rendered = module.render();
    let mb_bytes = crate::mir::binary::encode(&rendered);
    let entry_rel = source_path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "source.tess".to_string());
    let references = manifest_tlb_references(
        &project.manifest,
        &project.manifest_dir,
        &artifacts.package_name,
    );
    let mut extra_entries = bundle.entries.clone();
    if !extra_asm.is_empty() {
        extra_entries.push((crate::tlb::TLB_BRIDGE.to_string(), extra_asm.into_bytes()));
    }
    let tlb_bytes = crate::tlb::pack_tlb_deps(
        &artifacts.package_name,
        target,
        &entry_rel,
        artifacts.abi_version,
        &artifacts.hash,
        artifacts.manifest_json.as_bytes(),
        artifacts.header.as_bytes(),
        &mb_bytes,
        &project.sources,
        &references,
        &bundle.deps_meta,
        &extra_entries,
    )?;
    let out_path = standalone_tlb_output_path(source_path, options);
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("cannot create {}: {err}", parent.display()))?;
        }
    }
    fs::write(&out_path, &tlb_bytes)
        .map_err(|err| format!("cannot write {}: {err}", out_path.display()))?;
    println!("built {}", out_path.display());
    let copy_dir = out_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    apply_copy_entries(&project.manifest_dir, &project.manifest, &copy_dir)?;
    Ok(0)
}

/// Build dynamic plugins: compile the source to `.mb`, pack the `.tlb` Tess
/// Library archive, then rebuild the `.dll`/`.so` from the archive's `.mb`.
/// Plugins declared only by `tlb` skip straight to the `.mb` rebuild (v0.6.6).
fn prepare_plugins(
    checked: &mut CheckedProgram,
    options: &Options,
    roots: &module::StdlibRoots,
    main_output: Option<&Path>,
) -> Result<u8, String> {
    let Some(mode) = checked.plugins.mode else {
        return Ok(0);
    };
    if mode == crate::plugin::PluginMode::Static {
        // The bridge is generated as MIR during code generation (M22H); the
        // bundled plugin source (or unpacked `.tlb` sources) is already part
        // of the module graph.
        return Ok(0);
    }
    let manifest_dir = checked
        .plugins
        .manifest_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from("."));
    let target = crate::plugin::target_triple();
    if let Some(manifest_snapshot) = checked.plugins.manifest.as_ref() {
        validate_copy_entries(&manifest_dir, manifest_snapshot)?;
    }
    for index in 0..checked.plugins.specs.len() {
        if checked.plugins.specs[index].lib_path.is_some() {
            continue;
        }
        let alias = checked.plugins.specs[index].alias.clone();
        let contract = checked.plugins.specs[index].contract.clone();
        let configured_output = checked.plugins.specs[index].output.clone();
        let library_version = checked.plugins.specs[index].library_version.clone();
        // v0.6.10: package metadata (`.h`, `.tessabi.json`, `.tlb`,
        // `tess_abi.h`) always stays under `dist/`.
        let dist_root = manifest_dir.join("dist");
        let package_dir = dist_root.join(&alias);
        let lib_name = format!(
            "{}.{}.{}",
            alias,
            library_version,
            crate::plugin::library_ext()
        );
        // Output directory priority: per-plugin `output` / `[build]
        // plugin-output`, then the main program's directory for `build`, then
        // the legacy `dist/<alias>/<target>/` layout for `run`.
        // v0.6.11: plugins declared with `export` are dependencies of another
        // plugin; their library path follows `dependency_lib_path` so the
        // dependent plugin's bridge string constant matches.
        let is_dependency = checked
            .plugins
            .manifest
            .as_ref()
            .and_then(|manifest| manifest.plugins.iter().find(|plugin| plugin.alias == alias))
            .map(|plugin| plugin.export.is_some())
            .unwrap_or(false);
        let lib_dir = if is_dependency {
            match &configured_output {
                Some(dir) => manifest_dir.join(dir),
                None => package_dir.join(target),
            }
        } else if let Some(dir) = &configured_output {
            manifest_dir.join(dir)
        } else if let Some(main) = main_output {
            match main.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
                _ => PathBuf::from("."),
            }
        } else {
            package_dir.join(target)
        };
        fs::create_dir_all(&package_dir)
            .map_err(|err| format!("cannot create {}: {err}", package_dir.display()))?;
        fs::create_dir_all(&lib_dir)
            .map_err(|err| format!("cannot create {}: {err}", lib_dir.display()))?;
        let lib_path = lib_dir.join(&lib_name);

        let mut plugin_options = CodegenOptions {
            debug: options.debug,
            json_errors: options.json_errors,
            source_file: format!("<plugin {alias}>"),
            link_args: options.link_args.clone(),
            cdylib: true,
            ..CodegenOptions::default()
        };

        if let Some(source_path) = checked.plugins.specs[index].source_path.clone() {
            let source_display = source_path.to_string_lossy().to_string();
            let source = fs::read_to_string(&source_path)
                .map_err(|err| format!("cannot read {source_display}: {err}"))?;
            let manifest_snapshot = checked.plugins.manifest.clone().ok_or_else(|| {
                format!("E4020: plugin `{alias}` requires a `tess.toml` manifest")
            })?;
            let mut bundle = load_plugin_dependency_bundle(
                &manifest_snapshot,
                &manifest_dir,
                &checked.plugins.manifest_file,
                &checked.plugins.manifest_source,
                &alias,
                roots,
                target,
                false,
            )?;
            if print_abi_diagnostics(&bundle.diagnostics, options.json) > 0 {
                return Ok(1);
            }
            let (loaded, ids) =
                module::load_graph_with_plugins(&source_path, roots, &bundle.defs)?;
            for dep in &mut bundle.specs {
                if let Some(key) = ids.api_keys.get(&dep.alias) {
                    dep.api_key = key.clone();
                }
                if let Some(key) = ids.source_keys.get(&dep.alias) {
                    dep.source_key = key.clone();
                }
                dep.static_unit = ids.source.get(&dep.alias).copied();
            }
            let externs = crate::plugin::extern_symbols(&bundle.specs);
            let extern_set: std::collections::HashSet<String> = externs.keys().cloned().collect();
            let (loaded, table, diagnostics) = analyze_loaded(loaded, &extern_set);
            if print_module_diagnostics(&diagnostics, &loaded.graph, options.json) > 0 {
                return Ok(1);
            }
            // v0.6.9: the plugin library links through the shared-object path,
            // which also needs the declared `extern` import allowlist.
            plugin_options.extern_imports = loaded.graph.lowered.extern_imports();
            let manifest = crate::plugin::contract_manifest(&alias, &contract);
            let (exports, structs, abi_diagnostics) = abi::validate_lib(
                &manifest,
                &loaded.graph.lowered,
                &source_display,
                &source,
                &source_display,
                &source,
            );
            if print_abi_diagnostics(&abi_diagnostics, options.json) > 0 {
                return Ok(1);
            }
            let artifacts = abi::generate_artifacts(&manifest, exports, structs);
            // Auto-built plugins are loaded from the library just produced, so
            // the bridge must pass the generated contract hash/version rather
            // than a stale checked-in `.tessabi.json` (M22H).
            checked.plugins.specs[index].contract.hash = artifacts.hash.clone();
            checked.plugins.specs[index].contract.abi_version = artifacts.abi_version;
            fs::write(dist_root.join("tess_abi.h"), &artifacts.abi_header)
                .map_err(|err| format!("cannot write tess_abi.h: {err}"))?;
            fs::write(
                package_dir.join(&artifacts.header_file_name),
                &artifacts.header,
            )
            .map_err(|err| format!("cannot write {}: {err}", artifacts.header_file_name))?;
            fs::write(
                package_dir.join(&artifacts.manifest_file_name),
                &artifacts.manifest_json,
            )
            .map_err(|err| format!("cannot write {}: {err}", artifacts.manifest_file_name))?;

            // v0.6.6: plugin compilation targets `.mb` first, then packs the
            // `.tlb` archive (sources + contract + header + compiled MIR).
            let plugin_build = if bundle.specs.is_empty() {
                None
            } else {
                Some(crate::bridge::PluginBuild {
                    mode,
                    specs: bundle.specs.clone(),
                })
            };
            let (module, extra_asm) = match crate::cdylib::lower_cdylib_mir_with_plugins(
                &loaded.graph.lowered,
                &table,
                &artifacts,
                target,
                &externs,
                plugin_build.as_ref(),
            ) {
                Ok(result) => result,
                Err(error) => {
                    return match error {
                        BuildError::Diagnostics(diagnostics) => {
                            let mapped = diagnostics
                                .into_iter()
                                .map(|diagnostic| {
                                    loaded.graph.map_lowered_diagnostic(diagnostic)
                                })
                                .collect::<Vec<_>>();
                            print_module_diagnostics(&mapped, &loaded.graph, options.json);
                            Ok(1)
                        }
                        BuildError::Message(message) => Err(message),
                    };
                }
            };
            let rendered = module.render();
            let mb_bytes = crate::mir::binary::encode(&rendered);
            let sources = collect_plugin_sources_with_deps(
                &loaded.graph,
                &source_path,
                &bundle.static_roots,
            );
            let entry_rel = source_path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| "source.tess".to_string());
            let references: Vec<crate::tlb::TlbReference> = checked
                .plugins
                .specs
                .iter()
                .enumerate()
                .filter(|(other, _)| *other != index)
                .filter_map(|(_, spec)| {
                    spec.tlb_path.as_ref().map(|path| crate::tlb::TlbReference {
                        alias: spec.alias.clone(),
                        path: tlb_reference_path(&manifest_dir, path),
                        hash: spec.contract.hash.clone(),
                    })
                })
                .collect();
            let mut extra_entries = bundle.entries.clone();
            if !extra_asm.is_empty() {
                extra_entries.push((crate::tlb::TLB_BRIDGE.to_string(), extra_asm.clone().into_bytes()));
            }
            let tlb_bytes = crate::tlb::pack_tlb_deps(
                &alias,
                target,
                &entry_rel,
                artifacts.abi_version,
                &artifacts.hash,
                artifacts.manifest_json.as_bytes(),
                artifacts.header.as_bytes(),
                &mb_bytes,
                &sources,
                &references,
                &bundle.deps_meta,
                &extra_entries,
            )?;
            let tlb_path = package_dir.join(format!("{alias}.tlb"));
            fs::write(&tlb_path, &tlb_bytes)
                .map_err(|err| format!("cannot write {}: {err}", tlb_path.display()))?;
            println!("built {}", tlb_path.display());

            // Non-single-file (dynamic) builds turn the archive's `.mb` back
            // into the host shared library.
            let decoded = crate::mir::binary::decode(&mb_bytes)
                .map_err(|message| format!("{}: {message}", tlb_path.display()))?;
            let parsed = crate::mir::parse::parse_program(&decoded)
                .map_err(|message| format!("{}: {message}", tlb_path.display()))?;
            crate::cdylib::build_shared_from_mir_with_asm(
                &parsed,
                &artifacts.manifest_json,
                &lib_path,
                options.emit_asm,
                &plugin_options,
                target,
                &extra_asm,
            )
            .map_err(build_error_message)?;
        } else if let Some(tlb_path) = checked.plugins.specs[index].tlb_path.clone() {
            // v0.6.6: a prebuilt `.tlb` supplies the contract and compiled MIR.
            let bytes = fs::read(&tlb_path)
                .map_err(|err| format!("cannot read {}: {err}", tlb_path.display()))?;
            let archive = crate::tlb::unpack_tlb(&bytes)?;
            // v0.6.9: derive the import allowlist from the archive's packaged
            // `.tess` sources (`extern [ "library" ] fn` declarations).
            plugin_options.extern_imports = extern_imports_from_tlb_sources(&archive);
            let mb_bytes = archive
                .entry(crate::tlb::TLB_MB)
                .ok_or_else(|| format!("{} is missing `plugin.mb`", tlb_path.display()))?;
            let decoded = crate::mir::binary::decode(mb_bytes)
                .map_err(|message| format!("{}: {message}", tlb_path.display()))?;
            let parsed = crate::mir::parse::parse_program(&decoded)
                .map_err(|message| format!("{}: {message}", tlb_path.display()))?;
            if parsed.target != target {
                return Err(format!(
                    "E4020: plugin `{alias}` tlb MIR targets `{}`, expected `{target}`",
                    parsed.target
                ));
            }
            let manifest_json = archive
                .entry(&format!("{alias}.tessabi.json"))
                .ok_or_else(|| format!("{} is missing `{alias}.tessabi.json`", tlb_path.display()))?
                .to_vec();
            let header = archive
                .entry(&format!("{alias}.h"))
                .ok_or_else(|| format!("{} is missing `{alias}.h`", tlb_path.display()))?
                .to_vec();
            fs::write(package_dir.join(format!("{alias}.h")), header)
                .map_err(|err| format!("cannot write {alias}.h: {err}"))?;
            fs::write(
                package_dir.join(format!("{alias}.tessabi.json")),
                &manifest_json,
            )
            .map_err(|err| format!("cannot write {alias}.tessabi.json: {err}"))?;
            let manifest_text = String::from_utf8(manifest_json)
                .map_err(|_| format!("{}.tessabi.json is not UTF-8", tlb_path.display()))?;
            // v0.6.11: materialise embedded dynamic dependencies from
            // `deps/<alias>/plugin.mb` to their bridge path before building
            // the current plugin library.
            if let Some(manifest_snapshot) = checked.plugins.manifest.clone() {
                for dep in archive.meta.deps.clone() {
                    if dep.export != "dynamic" {
                        continue;
                    }
                    let prefix = format!("{}{}/", crate::tlb::TLB_DEPS_PREFIX, dep.alias);
                    let Some(dep_mb) = archive.entry(&format!("{prefix}plugin.mb")) else {
                        return Err(format!(
                            "E9007: plugin `{alias}` tlb is missing `{prefix}plugin.mb`"
                        ));
                    };
                    let dep_contract = archive
                        .entry(&format!("{prefix}{}.tessabi.json", dep.alias))
                        .ok_or_else(|| {
                            format!(
                                "E9007: plugin `{alias}` tlb is missing `{prefix}{}.tessabi.json`",
                                dep.alias
                            )
                        })?;
                    let dep_contract_text = String::from_utf8(dep_contract.to_vec())
                        .map_err(|_| format!("{prefix}{}.tessabi.json is not UTF-8", dep.alias))?;
                    let dep_decoded = crate::mir::binary::decode(dep_mb)
                        .map_err(|message| format!("{prefix}plugin.mb: {message}"))?;
                    let dep_parsed = crate::mir::parse::parse_program(&dep_decoded)
                        .map_err(|message| format!("{prefix}plugin.mb: {message}"))?;
                    if dep_parsed.target != target {
                        return Err(format!(
                            "E4020: dependency plugin `{}` tlb MIR targets `{}`, expected `{target}`",
                            dep.alias, dep_parsed.target
                        ));
                    }
                    let dep_lib_path =
                        derived_dep_lib_path(&manifest_dir, &manifest_snapshot, &dep.alias, target);
                    let dep_asm = archive
                        .entry(&format!("{prefix}bridge.s"))
                        .and_then(|bytes| std::str::from_utf8(bytes).ok())
                        .unwrap_or("");
                    crate::cdylib::build_shared_from_mir_with_asm(
                        &dep_parsed,
                        &dep_contract_text,
                        &dep_lib_path,
                        options.emit_asm,
                        &plugin_options,
                        target,
                        dep_asm,
                    )
                    .map_err(build_error_message)?;
                }
            }
            let plugin_asm = archive
                .entry(crate::tlb::TLB_BRIDGE)
                .and_then(|bytes| std::str::from_utf8(bytes).ok())
                .unwrap_or("");
            crate::cdylib::build_shared_from_mir_with_asm(
                &parsed,
                &manifest_text,
                &lib_path,
                options.emit_asm,
                &plugin_options,
                target,
                plugin_asm,
            )
            .map_err(build_error_message)?;
        } else {
            return Err(format!(
                "plugin `{alias}` needs `source` or `tlb` in dynamic mode"
            ));
        }
        println!("built {}", lib_path.display());
        if let Some(manifest_snapshot) = checked.plugins.manifest.as_ref() {
            apply_copy_entries(&manifest_dir, manifest_snapshot, &lib_dir)?;
        }
        let absolute = fs::canonicalize(&lib_path).unwrap_or(lib_path);
        checked.plugins.specs[index].lib_path = Some(absolute);
    }
    Ok(0)
}

/// `--rebuild-runtime`: refresh the prebuilt archive before a compile. The
/// default link path uses `tess-link` and the self-hosted runtime archive.
fn rebuild_runtime_if_requested(options: &Options) -> Result<Option<u8>, String> {
    if !options.rebuild_runtime {
        return Ok(None);
    }
    let code = build_runtime_archive(options, None, true)?;
    if code != 0 {
        return Ok(Some(code));
    }
    Ok(None)
}

fn run_build(paths: &[String], options: &Options) -> Result<u8, String> {
    if let Some(code) = rebuild_runtime_if_requested(options)? {
        return Ok(code);
    }
    let target = crate::target::TargetSpec::resolve(options.target.as_deref())?;
    if options.lib {
        return run_build_lib(options);
    }
    if paths.len() == 1 {
        let extension = Path::new(&paths[0])
            .extension()
            .and_then(|ext| ext.to_str());
        if extension == Some("mir") || extension == Some("mb") {
            let mir_path = PathBuf::from(&paths[0]);
            if !mir_path.is_file() {
                return Err(format!("not a source file: {}", mir_path.display()));
            }
            if extension == Some("mb") {
                return run_build_mb(&mir_path, options);
            }
            return run_build_mir(&mir_path, options);
        }
    }
    let source_path = single_source(paths)?;
    if let Some(status) = try_build_plugin_library(&source_path, options)? {
        return Ok(status);
    }
    let roots = stdlib_roots(options)?;
    let Some(mut checked) = load_and_check(&source_path, options, &roots)? else {
        return Ok(1);
    };
    validate_checked_copy(&checked)?;
    if options.plugin_mode.is_some()
        && !program_has_main(&checked.loaded.graph.lowered)
    {
        return Err(
            "E4020: `--plugin-mode` input is neither a declared plugin source or `[lib] root` nor a host program with `main`"
                .to_string(),
        );
    }

    let output = options
        .output
        .clone()
        .unwrap_or_else(|| target.output_path(&source_path));

    // M18: optionally emit the target-independent MIR (`.mir`) and its
    // binary compressed container (`.mb`, v0.6.5) before assembly.
    if options.emit_mir || options.emit_mb {
        let target = target.triple;
        let externs: std::collections::HashSet<String> =
            checked.plugins.externs.keys().cloned().collect();
        match crate::lower::lower_program_with_externs(
            &checked.loaded.graph.lowered,
            &checked.table,
            target,
            &externs,
            &checked.plugins.externs,
        ) {
            Ok(module) => {
                let errors = module.verify();
                if !errors.is_empty() {
                    eprintln!(
                        "tessrc: internal MIR verification failed ({} error(s))",
                        errors.len()
                    );
                    for error in errors.iter().take(20) {
                        eprintln!("tessrc:   {error}");
                    }
                    return Ok(2);
                }
                let rendered = module.render();
                if options.emit_mir {
                    let mir_path = output.with_extension("mir");
                    fs::write(&mir_path, &rendered)
                        .map_err(|err| format!("cannot write {}: {err}", mir_path.display()))?;
                    println!("emitted {}", mir_path.display());
                }
                if options.emit_mb {
                    let mb_path = output.with_extension("mb");
                    fs::write(&mb_path, crate::mir::binary::encode(&rendered))
                        .map_err(|err| format!("cannot write {}: {err}", mb_path.display()))?;
                    println!("emitted {}", mb_path.display());
                }
            }
            Err(diagnostics) => {
                let mapped = diagnostics
                    .into_iter()
                    .map(|diagnostic| checked.loaded.graph.map_lowered_diagnostic(diagnostic))
                    .collect::<Vec<_>>();
                print_module_diagnostics(&mapped, &checked.loaded.graph, options.json);
                return Ok(1);
            }
        }
    }

    // M20: optionally encode the assembly into an ELF64/COFF object with the
    // self-hosted assembler and object writer.
    if options.emit_obj {
        let object_path = output.with_extension(target.object_ext());
        match codegen::emit_object_file(
            &checked.loaded.graph.lowered,
            &checked.table,
            &object_path,
            &codegen_options(
                options,
                &source_path,
                &checked.loaded.graph.module_ids,
                &checked.plugins,
            ),
        ) {
            Ok(path) => println!("emitted {}", path.display()),
            Err(BuildError::Diagnostics(diagnostics)) => {
                let mapped = diagnostics
                    .into_iter()
                    .map(|diagnostic| checked.loaded.graph.map_lowered_diagnostic(diagnostic))
                    .collect::<Vec<_>>();
                print_module_diagnostics(&mapped, &checked.loaded.graph, options.json);
                return Ok(1);
            }
            Err(BuildError::Message(message)) => return Err(message),
        }
    }

    // `--no-link` stops after the highest requested artifact.
    if options.no_link {
        if !options.emit_mir && !options.emit_mb && !options.emit_asm && !options.emit_obj {
            return Err(
                "`--no-link` requires `--emit-mir`, `--emit-mb`, `--emit-asm` or `--emit-obj`"
                    .to_string(),
            );
        }
        if options.emit_asm && !options.emit_obj {
            let asm_path = output.with_extension("s");
            match codegen::emit_assembly_file(
                &checked.loaded.graph.lowered,
                &checked.table,
                &asm_path,
                &codegen_options(
                    options,
                    &source_path,
                    &checked.loaded.graph.module_ids,
                    &checked.plugins,
                ),
            ) {
                Ok(path) => println!("emitted {}", path.display()),
                Err(BuildError::Diagnostics(diagnostics)) => {
                    let mapped = diagnostics
                        .into_iter()
                        .map(|diagnostic| checked.loaded.graph.map_lowered_diagnostic(diagnostic))
                        .collect::<Vec<_>>();
                    print_module_diagnostics(&mapped, &checked.loaded.graph, options.json);
                    return Ok(1);
                }
                Err(BuildError::Message(message)) => return Err(message),
            }
        }
        return Ok(0);
    }

    if checked.plugins.mode.is_some() && !target.is_host() {
        return Err(format!(
            "E4020: plugin bridge builds target the host `{}` only (requested `{}`)",
            crate::target::TargetSpec::host_triple(),
            target.triple
        ));
    }
    let plugin_status = prepare_plugins(&mut checked, options, &roots, Some(&output))?;
    if plugin_status != 0 {
        return Ok(plugin_status);
    }

    let mut build_options = linked_codegen_options(
        options,
        &source_path,
        &checked.loaded.graph.module_ids,
        &checked.plugins,
    )?;
    build_options.extern_imports = checked.loaded.graph.lowered.extern_imports();
    match codegen::build_executable_typed_with(
        &checked.loaded.graph.lowered,
        &checked.table,
        &source_path,
        &output,
        options.emit_asm,
        &build_options,
    ) {
        Ok(output) => {
            println!("built {}", output.display());
            let copy_dir = output
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            apply_checked_copy(&checked, &copy_dir)?;
            if checked.plugins.mode == Some(crate::plugin::PluginMode::Static) {
                let mut specs: Vec<&crate::plugin::PluginSpec> =
                    checked.plugins.specs.iter().collect();
                specs.sort_by(|left, right| left.alias.cmp(&right.alias));
                for spec in specs {
                    println!("bundled {} {}", spec.alias, spec.contract.hash);
                }
            }
            Ok(0)
        }
        Err(BuildError::Diagnostics(diagnostics)) => {
            let mapped = diagnostics
                .into_iter()
                .map(|diagnostic| checked.loaded.graph.map_lowered_diagnostic(diagnostic))
                .collect::<Vec<_>>();
            print_module_diagnostics(&mapped, &checked.loaded.graph, options.json);
            Ok(1)
        }
        Err(BuildError::Message(message)) => Err(message),
    }
}

/// v0.6.3: `build <file.mir>` compiles a mir-v1 intermediate representation
/// file through the self-hosted backend without running the frontend.
///
/// Parsing, MIR verification and backend/toolchain failures are reported on
/// stderr and exit with status 2; no partial object or executable is written.
fn run_build_mir(source_path: &Path, options: &Options) -> Result<u8, String> {
    reject_mir_input_options(".mir", options)?;
    let source = fs::read_to_string(source_path)
        .map_err(|err| format!("cannot read {}: {err}", source_path.display()))?;
    let module = crate::mir::parse::parse_program(&source)
        .map_err(|message| format!("{}: {message}", source_path.display()))?;
    build_mir_module(source_path, module, ".mir", options)
}

/// v0.6.5: `build <file.mb>` compiles the binary compressed `.mir` container
/// by decoding it back to the exact `.mir` text and reusing the `.mir` build
/// path. Corrupt containers fail closed with exit code 2 and no partial
/// artifact.
fn run_build_mb(source_path: &Path, options: &Options) -> Result<u8, String> {
    reject_mir_input_options(".mb", options)?;
    let bytes = fs::read(source_path)
        .map_err(|err| format!("cannot read {}: {err}", source_path.display()))?;
    let source = crate::mir::binary::decode(&bytes)
        .map_err(|message| format!("{}: {message}", source_path.display()))?;
    let module = crate::mir::parse::parse_program(&source)
        .map_err(|message| format!("{}: {message}", source_path.display()))?;
    build_mir_module(source_path, module, ".mb", options)
}

/// Options that `.mir`/`.mb` inputs reject (v0.6.3/v0.6.5).
fn reject_mir_input_options(label: &str, options: &Options) -> Result<(), String> {
    if options.emit_mir {
        return Err(format!(
            "E4020: `--emit-mir` is not supported for `{label}` inputs"
        ));
    }
    if options.emit_mb {
        return Err(format!(
            "E4020: `--emit-mb` is not supported for `{label}` inputs"
        ));
    }
    if options.manifest.is_some() || options.plugin_mode.is_some() {
        return Err(format!(
            "E4020: manifests and plugins are not supported for `{label}` inputs"
        ));
    }
    if options.debug {
        return Err(format!(
            "E4020: `--debug` is not supported for `{label}` inputs"
        ));
    }
    if options.no_link && !options.emit_asm && !options.emit_obj {
        return Err(format!(
            "`--no-link` requires `--emit-asm` or `--emit-obj` for `{label}` inputs"
        ));
    }
    Ok(())
}

/// Shared backend path for parsed `.mir`/`.mb` modules.
fn build_mir_module(
    source_path: &Path,
    module: crate::mir::MirProgram,
    label: &str,
    options: &Options,
) -> Result<u8, String> {
    let host_target = crate::plugin::target_triple();
    let target = crate::target::TargetSpec::resolve(options.target.as_deref())?;
    if module.target != target.triple {
        return Err(format!(
            "E4020: `{label}` target `{}` does not match the selected target `{}` (host is `{host_target}`)",
            module.target, target.triple
        ));
    }
    let errors = module.verify();
    if !errors.is_empty() {
        let mut message = format!(
            "{}: MIR verification failed ({} error(s)):",
            source_path.display(),
            errors.len()
        );
        for error in errors.iter().take(20) {
            message.push_str("\n  ");
            message.push_str(&error.to_string());
        }
        return Err(message);
    }

    let output = options
        .output
        .clone()
        .unwrap_or_else(|| target.output_path(source_path));
    let empty_plugins = PluginContext {
        mode: None,
        specs: Vec::new(),
        externs: HashMap::new(),
        manifest_dir: None,
        manifest: None,
        manifest_file: String::new(),
        manifest_source: String::new(),
    };
    let mut build_options = codegen_options(options, source_path, &HashMap::new(), &empty_plugins);
    if !options.no_link {
        build_options.runtime_archive = Some(ensure_runtime_archive(options)?);
    }

    if options.emit_obj {
        let object_path = output.with_extension(target.object_ext());
        codegen::emit_object_file_from_mir(&module, &object_path, &build_options)
            .map_err(build_error_message)?;
        println!("emitted {}", object_path.display());
    }
    if options.no_link {
        if options.emit_asm && !options.emit_obj {
            let asm_path = output.with_extension("s");
            codegen::emit_assembly_file_from_mir(&module, &asm_path, &build_options)
                .map_err(build_error_message)?;
            println!("emitted {}", asm_path.display());
        }
        return Ok(0);
    }
    match codegen::build_executable_from_mir(&module, &output, options.emit_asm, &build_options) {
        Ok(output) => {
            println!("built {}", output.display());
            Ok(0)
        }
        Err(error) => Err(build_error_message(error)),
    }
}

fn build_error_message(error: BuildError) -> String {
    match error {
        BuildError::Diagnostics(diagnostics) => diagnostics
            .first()
            .map(|diagnostic| format!("{}: {}", diagnostic.code, diagnostic.message))
            .unwrap_or_else(|| "code generation failed".to_string()),
        BuildError::Message(message) => message,
    }
}

/// Build the Tess runtime static archive (v0.5 M21D onward).
///
/// Compiles every `runtime/core/*.tess` module (through M21I: mem, string,
/// format, array, panic, io, path, fs, cli, process, ffi, plugin), each as its
/// own root module, and archives them with `runtime/platform/linux/shim.s`;
/// M21H adds `runtime/platform/linux/ffi_guard.s` as a separately pulled member
/// so pure programs do not inherit its libc `longjmp`; M21I adds
/// `runtime/platform/linux/plugin_os.s` (dlopen/dlsym/dlerror) the same way:
/// only `plugin.o` references it, so pure programs stay libc-free. M22A adds
/// `runtime/platform/linux/start.s` (`_start`/`tess_exit`/`tess_set_args`) to
/// the same archive so `tessrc link` can produce a static executable.
///
/// M22M added the Windows x86-64 target (`tessrt.lib` from
/// `runtime/platform/windows/{shim,start}.s`); M22O added `fs.tess`, M22P
/// `process.tess` and M22R `plugin.tess` plus the Windows `plugin_os.s`
/// member. Cross-target builds are rejected with `E4020`; the target must
/// match the host.
fn run_build_runtime(options: &Options) -> Result<u8, String> {
    build_runtime_archive(options, options.output.clone(), true)
}

/// Rebuild the runtime archive. `explicit_output` overrides the default
/// `runtime/prebuilt/<triple>/libtessrt.a`; `--rebuild-runtime` passes `None`
/// so a user `-o` program path is never mistaken for the archive path.
fn build_runtime_archive(
    options: &Options,
    explicit_output: Option<PathBuf>,
    announce: bool,
) -> Result<u8, String> {
    let target_spec = crate::target::TargetSpec::resolve(options.target.as_deref())?;
    let target = target_spec.triple.to_string();
    let windows_target = target_spec.is_windows();
    let platform = target_spec.platform_dir();
    let object_format = target_spec.object_format;
    let archive_name = target_spec.archive_name();

    let runtime_dir = runtime_dir()?;
    let shim = runtime_dir.join("platform").join(platform).join("shim.s");
    if !shim.is_file() {
        return Err(format!("platform shim not found: {}", shim.display()));
    }
    let start = runtime_dir.join("platform").join(platform).join("start.s");
    if !start.is_file() {
        return Err(format!("entry shim not found: {}", start.display()));
    }
    // Both platforms ship an FFI guard member (M22Q added the CRT-free Windows
    // `setjmp`/`longjmp` implementation used by cdylib wrappers). M22R adds the
    // Windows plugin loader member (`LoadLibraryW`/`GetProcAddress`), matching
    // the Linux `dlopen`/`dlsym` shim; only plugin programs pull either in.
    let ffi_guard = runtime_dir
        .join("platform")
        .join(platform)
        .join("ffi_guard.s");
    let plugin_os = runtime_dir
        .join("platform")
        .join(platform)
        .join("plugin_os.s");
    if !ffi_guard.is_file() {
        return Err(format!("FFI guard shim not found: {}", ffi_guard.display()));
    }
    if !plugin_os.is_file() {
        return Err(format!("plugin OS shim not found: {}", plugin_os.display()));
    }

    // Each runtime source is compiled as its own root module. Cross-module
    // dependencies are compiler-injected externs that lower to the C ABI
    // symbols exported by the sibling modules, so no code is concatenated and
    // each archive member keeps its own local labels.
    let modules: Vec<(&str, Vec<(&str, &str)>)> = vec![
        (
            "mem.tess",
            vec![
                ("__tess_rt_state", "tess_rt_state"),
                ("__tess_rt_mmap", "tess_rt_mmap"),
                ("__tess_rt_munmap", "tess_rt_munmap"),
            ],
        ),
        (
            "string.tess",
            vec![
                ("__tess_alloc", "tess_alloc"),
                ("__tess_free", "tess_free"),
                ("__tess_array_buf_new", "tess_array_buf_new"),
            ],
        ),
        (
            "format.tess",
            vec![
                ("__tess_alloc", "tess_alloc"),
                ("__tess_free", "tess_free"),
                ("__tess_str_new", "tess_str_new"),
            ],
        ),
        (
            "array.tess",
            vec![
                ("__tess_alloc", "tess_alloc"),
                ("__tess_free", "tess_free"),
                ("__tess_str_retain", "tess_str_retain"),
                ("__tess_str_release", "tess_str_release"),
                ("__tess_str_eq", "tess_str_eq"),
                ("__tess_str_cmp", "tess_str_cmp"),
                ("__tess_map_retain", "tess_map_retain"),
                ("__tess_map_release", "tess_map_release"),
            ],
        ),
        (
            "map.tess",
            vec![
                ("__tess_alloc", "tess_alloc"),
                ("__tess_free", "tess_free"),
                ("__tess_str_retain", "tess_str_retain"),
                ("__tess_str_release", "tess_str_release"),
                ("__tess_str_eq", "tess_str_eq"),
                ("__tess_array_buf_reserve", "tess_array_buf_reserve"),
                ("__tess_array_buf_release", "tess_array_buf_release"),
                ("__tess_mir_array_new", "tess_mir_array_new"),
            ],
        ),
        (
            "json.tess",
            vec![
                ("__tess_alloc", "tess_alloc"),
                ("__tess_free", "tess_free"),
                ("__tess_str_new", "tess_str_new"),
                ("__tess_str_data", "tess_str_data"),
                ("__tess_str_len", "tess_str_len"),
                ("__tess_array_buf_reserve", "tess_array_buf_reserve"),
                ("__tess_rt_error_buffer", "tess_rt_error_buffer"),
            ],
        ),
        (
            "panic.tess",
            vec![
                ("__tess_alloc", "tess_alloc"),
                ("__tess_free", "tess_free"),
                ("__tess_i64_to_str", "tess_i64_to_str"),
                ("__tess_str_data", "tess_str_data"),
                ("__tess_str_len", "tess_str_len"),
                ("__tess_str_concat", "tess_str_concat"),
                ("__tess_rt_write", "tess_rt_write"),
                ("__tess_rt_exit", "tess_rt_exit"),
                ("__tess_rt_panic_state", "tess_rt_panic_state"),
                ("__tess_rt_frame_names", "tess_rt_frame_names"),
                ("__tess_rt_frame_lines", "tess_rt_frame_lines"),
                ("__tess_rt_scratch", "tess_rt_scratch"),
                ("__tess_rt_ffi_guard_active", "tess_rt_ffi_guard_active"),
                ("__tess_rt_ffi_guard_jump", "tess_rt_ffi_guard_jump"),
                ("__tess_ffi_set_guard_error", "tess_ffi_set_guard_error"),
            ],
        ),
        (
            "io.tess",
            vec![
                ("__tess_alloc", "tess_alloc"),
                ("__tess_free", "tess_free"),
                ("__tess_rt_write", "tess_rt_write"),
                ("__tess_rt_read", "tess_rt_read"),
            ],
        ),
        (
            "path.tess",
            vec![
                ("__tess_alloc", "tess_alloc"),
                ("__tess_free", "tess_free"),
                ("__tess_str_new", "tess_str_new"),
            ],
        ),
        (
            "fs.tess",
            vec![
                ("__tess_alloc", "tess_alloc"),
                ("__tess_free", "tess_free"),
                ("__tess_str_new", "tess_str_new"),
                ("__tess_str_data", "tess_str_data"),
                ("__tess_str_len", "tess_str_len"),
                ("__tess_array_buf_new", "tess_array_buf_new"),
                ("__tess_array_buf_reserve", "tess_array_buf_reserve"),
                ("__tess_array_sort", "tess_array_sort"),
                ("__tess_rt_open", "tess_rt_open"),
                ("__tess_rt_close", "tess_rt_close"),
                ("__tess_rt_lseek", "tess_rt_lseek"),
                ("__tess_rt_read", "tess_rt_read"),
                ("__tess_rt_write", "tess_rt_write"),
                ("__tess_rt_unlink", "tess_rt_unlink"),
                ("__tess_rt_rmdir", "tess_rt_rmdir"),
                ("__tess_rt_mkdir", "tess_rt_mkdir"),
                ("__tess_rt_getdents64", "tess_rt_getdents64"),
                ("__tess_rt_error_buffer", "tess_rt_error_buffer"),
                ("__tess_rt_error_default", "tess_rt_error_default"),
            ],
        ),
        (
            "cli.tess",
            vec![
                ("__tess_alloc", "tess_alloc"),
                ("__tess_array_buf_new", "tess_array_buf_new"),
                ("__tess_str_new", "tess_str_new"),
                ("__tess_rt_exit", "tess_rt_exit"),
                ("__tess_rt_argc", "tess_rt_argc"),
                ("__tess_rt_argv", "tess_rt_argv"),
                ("__tess_rt_envp", "tess_rt_envp"),
            ],
        ),
        (
            "process.tess",
            vec![
                ("__tess_alloc", "tess_alloc"),
                ("__tess_free", "tess_free"),
                ("__tess_str_new", "tess_str_new"),
                ("__tess_str_data", "tess_str_data"),
                ("__tess_str_len", "tess_str_len"),
                ("__tess_rt_read", "tess_rt_read"),
                ("__tess_rt_write", "tess_rt_write"),
                ("__tess_rt_close", "tess_rt_close"),
                ("__tess_rt_pipe", "tess_rt_pipe"),
                ("__tess_rt_spawn_shell", "tess_rt_spawn_shell"),
                ("__tess_rt_spawn_program", "tess_rt_spawn_program"),
                ("__tess_rt_wait4", "tess_rt_wait4"),
                ("__tess_rt_poll", "tess_rt_poll"),
                ("__tess_rt_set_noinherit", "tess_rt_set_noinherit"),
                ("__tess_rt_shell_quote_char", "tess_rt_shell_quote_char"),
                ("__tess_rt_error_buffer", "tess_rt_error_buffer"),
            ],
        ),
        (
            "ffi.tess",
            vec![
                ("__tess_alloc", "tess_alloc"),
                ("__tess_free", "tess_free"),
                ("__tess_i64_to_str", "tess_i64_to_str"),
                ("__tess_str_new", "tess_str_new"),
                ("__tess_str_release", "tess_str_release"),
                ("__tess_str_data", "tess_str_data"),
                ("__tess_str_len", "tess_str_len"),
                ("__tess_array_buf_new", "tess_array_buf_new"),
                ("__tess_array_release", "tess_array_release"),
                ("__tess_rt_ffi_state", "tess_rt_ffi_state"),
            ],
        ),
        (
            "plugin.tess",
            vec![
                ("__tess_alloc", "tess_alloc"),
                ("__tess_free", "tess_free"),
                ("__tess_i64_to_str", "tess_i64_to_str"),
                ("__tess_str_new", "tess_str_new"),
                ("__tess_str_release", "tess_str_release"),
                ("__tess_str_data", "tess_str_data"),
                ("__tess_str_len", "tess_str_len"),
                ("__tess_rt_ffi_state", "tess_rt_ffi_state"),
                (
                    "__tess_abi_result_from_status",
                    "tess_abi_result_from_status",
                ),
                ("__tess_rt_plugin_state", "tess_rt_plugin_state"),
                ("__tess_rt_sha256_k", "tess_rt_sha256_k"),
                ("__tess_rt_plugin_os_open", "tess_rt_plugin_os_open"),
                ("__tess_rt_plugin_os_symbol", "tess_rt_plugin_os_symbol"),
                ("__tess_rt_plugin_os_error", "tess_rt_plugin_os_error"),
                (
                    "__tess_rt_plugin_call_version",
                    "tess_rt_plugin_call_version",
                ),
                ("__tess_rt_plugin_call_info", "tess_rt_plugin_call_info"),
                ("__tess_rt_open", "tess_rt_open"),
                ("__tess_rt_close", "tess_rt_close"),
                ("__tess_rt_read", "tess_rt_read"),
            ],
        ),
        (
            "dynlib.tess",
            vec![
                ("__tess_alloc", "tess_alloc"),
                ("__tess_free", "tess_free"),
                ("__tess_str_new", "tess_str_new"),
                ("__tess_str_data", "tess_str_data"),
                ("__tess_str_len", "tess_str_len"),
                ("__tess_str_release", "tess_str_release"),
                ("__rt_str_data", "tess_str_data"),
                ("__tess_rt_error_buffer", "tess_rt_error_buffer"),
                ("__tess_rt_plugin_os_open", "tess_rt_plugin_os_open"),
                ("__tess_rt_plugin_os_symbol", "tess_rt_plugin_os_symbol"),
                ("__tess_rt_plugin_os_error", "tess_rt_plugin_os_error"),
                (
                    "__tess_rt_plugin_call_version",
                    "tess_rt_plugin_call_version",
                ),
                ("__tess_rt_plugin_call_info", "tess_rt_plugin_call_info"),
                (
                    "__tess_rt_plugin_call_last_error",
                    "tess_rt_plugin_call_last_error",
                ),
            ],
        ),
    ];

    // Both targets compile every core module. M22O added the W-API filesystem
    // primitives to `platform/windows/shim.s`; M22P added the
    // CreatePipe/CreateProcessW process primitives; M22R adds the
    // LoadLibraryW/GetProcAddress plugin primitives in
    // `platform/windows/plugin_os.s`, so `plugin.tess` is built for Windows too.
    let extension = object_format.extension();
    let mut members: Vec<(String, Vec<u8>)> = Vec::new();
    for (file, extern_pairs) in &modules {
        let source = runtime_dir.join("core").join(file);
        if !source.is_file() {
            return Err(format!(
                "runtime source not found: {} (set TESS_RUNTIME_DIR or run from the repository root)",
                source.display()
            ));
        }

        let mut extern_names = std::collections::HashSet::new();
        let mut extern_symbols: HashMap<String, String> = HashMap::new();
        for (surface, symbol) in extern_pairs {
            extern_names.insert((*surface).to_string());
            extern_symbols.insert((*surface).to_string(), (*symbol).to_string());
        }

        let loaded = module::load_graph(&source, &module::StdlibRoots::default())?;
        let (loaded, table, diagnostics) = analyze_loaded(loaded, &extern_names);
        let errors = print_module_diagnostics(&diagnostics, &loaded.graph, options.json);
        if errors > 0 {
            return Ok(1);
        }

        let mut mir = match crate::lower::lower_program_with_externs(
            &loaded.graph.lowered,
            &table,
            &target,
            &extern_names,
            &extern_symbols,
        ) {
            Ok(mir) => mir,
            Err(diagnostics) => {
                let mapped = diagnostics
                    .into_iter()
                    .map(|diagnostic| loaded.graph.map_lowered_diagnostic(diagnostic))
                    .collect::<Vec<_>>();
                print_module_diagnostics(&mapped, &loaded.graph, options.json);
                return Ok(1);
            }
        };

        // Expose every `pub fn` under its bare C ABI name. Runtime modules are
        // roots here, but stripping a `module::` prefix keeps this correct if a
        // future source switches to the module graph.
        let mut renames: HashMap<String, String> = HashMap::new();
        for decl in &loaded.graph.lowered.decls {
            if let crate::ast::Decl::Fn(function) = decl {
                if matches!(function.visibility, crate::ast::Visibility::Public) {
                    let declared = function.name.name.clone();
                    let bare = declared
                        .rsplit("::")
                        .next()
                        .unwrap_or(declared.as_str())
                        .to_string();
                    renames.insert(format!("tess_fn_{declared}"), bare);
                }
            }
        }
        crate::lower::rename_symbols(&mut mir, &renames);

        let verify_errors = mir.verify();
        if !verify_errors.is_empty() {
            eprintln!(
                "tessrc: internal MIR verification failed for runtime module `{file}` ({} error(s))",
                verify_errors.len()
            );
            for error in verify_errors.iter().take(20) {
                eprintln!("tessrc:   {error}");
            }
            return Ok(2);
        }

        let assembly =
            crate::backend::x86_64::emit_module(&mir, options.json_errors).map_err(|message| {
                format!("tessrc: runtime module `{file}` code generation failed: {message}")
            })?;
        let object = crate::asm::assemble(&assembly, object_format)
            .map_err(|message| format!("tess-asm: {file}: {message}"))?;
        let bytes = object
            .write()
            .map_err(|message| format!("tess-obj: {file}: {message}"))?;
        let stem = file.strip_suffix(".tess").unwrap_or(file);
        members.push((format!("{stem}.{extension}"), bytes));
    }

    let shim_source = fs::read_to_string(&shim)
        .map_err(|err| format!("cannot read {}: {err}", shim.display()))?;
    let shim_object = crate::asm::assemble(&shim_source, object_format)
        .map_err(|message| format!("tess-asm: shim error: {message}"))?;
    let shim_bytes = shim_object
        .write()
        .map_err(|message| format!("tess-obj: shim error: {message}"))?;
    members.push((format!("shim.{extension}"), shim_bytes));

    let ffi_guard_source = fs::read_to_string(&ffi_guard)
        .map_err(|err| format!("cannot read {}: {err}", ffi_guard.display()))?;
    let ffi_guard_object = crate::asm::assemble(&ffi_guard_source, object_format)
        .map_err(|message| format!("tess-asm: ffi guard error: {message}"))?;
    let ffi_guard_bytes = ffi_guard_object
        .write()
        .map_err(|message| format!("tess-obj: ffi guard error: {message}"))?;
    members.push((format!("ffi_guard.{extension}"), ffi_guard_bytes));

    let plugin_os_source = fs::read_to_string(&plugin_os)
        .map_err(|err| format!("cannot read {}: {err}", plugin_os.display()))?;
    let plugin_os_object = crate::asm::assemble(&plugin_os_source, object_format)
        .map_err(|message| format!("tess-asm: plugin OS shim error: {message}"))?;
    let plugin_os_bytes = plugin_os_object
        .write()
        .map_err(|message| format!("tess-obj: plugin OS shim error: {message}"))?;
    members.push((format!("plugin_os.{extension}"), plugin_os_bytes));

    let start_source = fs::read_to_string(&start)
        .map_err(|err| format!("cannot read {}: {err}", start.display()))?;
    let start_object = crate::asm::assemble(&start_source, object_format)
        .map_err(|message| format!("tess-asm: start error: {message}"))?;
    let start_bytes = start_object
        .write()
        .map_err(|message| format!("tess-obj: start error: {message}"))?;
    members.push((format!("start.{extension}"), start_bytes));
    let archive = if windows_target {
        crate::obj::archive::write_coff_archive(&members)
            .map_err(|message| format!("tess-ar: error: {message}"))?
    } else {
        crate::obj::archive::write_archive(&members)
            .map_err(|message| format!("tess-ar: error: {message}"))?
    };

    let output = explicit_output.unwrap_or_else(|| {
        runtime_dir
            .join("prebuilt")
            .join(&target)
            .join(archive_name)
    });
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("cannot create {}: {err}", parent.display()))?;
    }
    fs::write(&output, archive)
        .map_err(|err| format!("cannot write {}: {err}", output.display()))?;
    if announce {
        println!("built {}", output.display());
    }
    Ok(0)
}

/// Locate the runtime source tree.
///
/// `TESS_RUNTIME_DIR` wins. Otherwise try the historical `runtime/` relative to
/// the current directory, then the repository layout used by integration tests
/// (package root `compiler/`) and by the built executable
/// (`target/release/tessrc`).
fn runtime_dir() -> Result<PathBuf, String> {
    if let Some(dir) = env::var_os("TESS_RUNTIME_DIR") {
        let dir = PathBuf::from(dir);
        if dir.join("core").join("mem.tess").is_file() {
            return Ok(dir);
        }
        return Err(format!(
            "TESS_RUNTIME_DIR does not contain `core/mem.tess`: {}",
            dir.display()
        ));
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(cwd) = env::current_dir() {
        candidates.push(cwd.join("runtime"));
        candidates.push(cwd.join("..").join("runtime"));
        candidates.push(cwd.join("compiler").join("runtime"));
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("runtime"));
            candidates.push(dir.join("..").join("..").join("runtime"));
            candidates.push(dir.join("..").join("..").join("..").join("runtime"));
        }
    }
    for candidate in candidates {
        if candidate.join("core").join("mem.tess").is_file() {
            return Ok(candidate);
        }
    }
    Err(
        "runtime sources not found; set TESS_RUNTIME_DIR or run from the repository root"
            .to_string(),
    )
}

/// Ensure `runtime/prebuilt/<target>/libtessrt.a` (Linux) or
/// `tessrt.lib` (Windows) exists and is newer than the runtime sources,
/// rebuilding it atomically when necessary (v0.5 M22D/M22M).
///
/// The archive is written to a unique temporary file in the same directory and
/// renamed into place, so concurrent `tessrc` builds never observe a partial
/// archive. Rebuilds are silent: the stable build stdout keeps only the
/// `emitted`/`built` lines.
fn ensure_runtime_archive(options: &Options) -> Result<PathBuf, String> {
    let target_spec = crate::target::TargetSpec::resolve(options.target.as_deref())?;
    let target = target_spec.triple.to_string();
    let platform = target_spec.platform_dir();
    let archive_name = target_spec.archive_name();
    let dir = runtime_dir()?;
    let archive = dir.join("prebuilt").join(&target).join(archive_name);
    if archive_is_fresh(&dir, platform, &archive) {
        return Ok(archive);
    }

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temp = archive.with_file_name(format!(".libtessrt-{}-{stamp}.tmp", std::process::id()));
    let code = build_runtime_archive(options, Some(temp.clone()), false)?;
    if code != 0 {
        let _ = fs::remove_file(&temp);
        return Err("failed to build the Tess runtime archive".to_string());
    }
    if let Some(parent) = archive.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("cannot create {}: {err}", parent.display()))?;
    }
    match fs::rename(&temp, &archive) {
        Ok(()) => Ok(archive),
        Err(_) if archive.is_file() => {
            let _ = fs::remove_file(&temp);
            Ok(archive)
        }
        Err(err) => {
            let _ = fs::remove_file(&temp);
            Err(format!("cannot install {}: {err}", archive.display()))
        }
    }
}

/// Resolve the host runtime archive for callers outside the CLI (`tessrc dap`).
pub(crate) fn host_runtime_archive() -> Result<PathBuf, String> {
    ensure_runtime_archive(&Options::default())
}

/// True when `archive` exists and is at least as new as every runtime source.
fn archive_is_fresh(runtime_dir: &Path, platform: &str, archive: &Path) -> bool {
    let Ok(archive_meta) = fs::metadata(archive) else {
        return false;
    };
    let Ok(archive_time) = archive_meta.modified() else {
        return false;
    };
    let mut sources: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = fs::read_dir(runtime_dir.join("core")) {
        for entry in entries.flatten() {
            if entry.path().extension().is_some_and(|ext| ext == "tess") {
                sources.push(entry.path());
            }
        }
    }
    if let Ok(entries) = fs::read_dir(runtime_dir.join("platform").join(platform)) {
        for entry in entries.flatten() {
            if entry.path().extension().is_some_and(|ext| ext == "s") {
                sources.push(entry.path());
            }
        }
    }
    for source in sources {
        if let Ok(meta) = fs::metadata(&source) {
            if let Ok(modified) = meta.modified() {
                if modified > archive_time {
                    return false;
                }
            }
        }
    }
    true
}

/// Parse `--allow-import-from <library>:<symbol>` (v0.6.2).
fn parse_import_allow_from(spec: &str) -> Result<crate::link::ImportAllow, String> {
    let Some((library, symbol)) = spec.split_once(':') else {
        return Err(format!(
            "`--allow-import-from` expects `<library>:<symbol>`, found `{spec}`"
        ));
    };
    if library.is_empty() || symbol.is_empty() {
        return Err(format!(
            "`--allow-import-from` expects `<library>:<symbol>`, found `{spec}`"
        ));
    }
    Ok(crate::link::ImportAllow::from_library(symbol, library))
}

/// Link objects and archives with the self-hosted linker (v0.5 M22A/M22B/M22J/M22K/M22L).
///
/// The Linux ELF path links against `libc.so.6` for the runtime allowlist; the
/// Windows PE path links COFF objects into a PE32+ console executable or DLL
/// using the `kernel32.dll` import allowlist. Unsupported symbols and features
/// fail closed.
fn run_link(paths: &[String], options: &Options) -> Result<u8, String> {
    let target = options
        .target
        .clone()
        .unwrap_or_else(|| crate::plugin::target_triple().to_string());
    let output = options
        .output
        .clone()
        .unwrap_or_else(|| PathBuf::from("a.out"));
    let link_options = crate::link::LinkOptions {
        inputs: paths.iter().map(PathBuf::from).collect(),
        output,
        target,
        entry: options.entry.clone(),
        print_map: options.print_map,
        shared: options.shared,
        exports: options.exports.clone(),
        allow_imports: options.allow_imports.clone(),
    };
    match crate::link::link(&link_options) {
        Ok(summary) => {
            if options.print_map {
                print!("{}", summary.map_text());
            }
            println!("linked {}", link_options.output.display());
            Ok(0)
        }
        Err(message) => {
            eprintln!("tess-link: error: {message}");
            Ok(2)
        }
    }
}

/// Compile a restricted Windows resource script into a COFF `.rsrc` object
/// (v0.5 M22L). The object is linked into PE32+ output by `tess-link`.
fn run_res(paths: &[String], options: &Options) -> Result<u8, String> {
    if paths.len() != 1 {
        return Err("`res` expects exactly one resource script".to_string());
    }
    let input = PathBuf::from(&paths[0]);
    if !input.is_file() {
        return Err(format!("not a resource script: {}", input.display()));
    }
    let output = options
        .output
        .clone()
        .unwrap_or_else(|| input.with_extension("obj"));
    match crate::res::compile_file(&input, &output) {
        Ok(()) => {
            println!("emitted {}", output.display());
            Ok(0)
        }
        Err(message) => {
            eprintln!("tess-res: error: {message}");
            Ok(2)
        }
    }
}

fn run_run(paths: &[String], options: &Options) -> Result<u8, String> {
    if let Some(code) = rebuild_runtime_if_requested(options)? {
        return Ok(code);
    }
    reject_cross_execution("run", options)?;
    let source_path = single_source(paths)?;
    let roots = stdlib_roots(options)?;
    let Some(mut checked) = load_and_check(&source_path, options, &roots)? else {
        return Ok(1);
    };
    validate_checked_copy(&checked)?;
    let plugin_status = prepare_plugins(&mut checked, options, &roots, None)?;
    if plugin_status != 0 {
        return Ok(plugin_status);
    }

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temp_dir = env::temp_dir().join(format!("tess-run-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&temp_dir)
        .map_err(|err| format!("cannot create {}: {err}", temp_dir.display()))?;
    let executable = temp_dir.join(if cfg!(windows) {
        "program.exe"
    } else {
        "program"
    });

    let mut build_options = linked_codegen_options(
        options,
        &source_path,
        &checked.loaded.graph.module_ids,
        &checked.plugins,
    )?;
    build_options.extern_imports = checked.loaded.graph.lowered.extern_imports();
    let build_result = codegen::build_executable_typed_with(
        &checked.loaded.graph.lowered,
        &checked.table,
        &source_path,
        &executable,
        options.emit_asm,
        &build_options,
    );
    if let Err(error) = build_result {
        let _ = fs::remove_dir_all(&temp_dir);
        return match error {
            BuildError::Diagnostics(diagnostics) => {
                let mapped = diagnostics
                    .into_iter()
                    .map(|diagnostic| checked.loaded.graph.map_lowered_diagnostic(diagnostic))
                    .collect::<Vec<_>>();
                print_module_diagnostics(&mapped, &checked.loaded.graph, options.json);
                Ok(1)
            }
            BuildError::Message(message) => Err(message),
        };
    }

    // v0.6.23: `run` has no artifact directory of its own; copy into `-o`'s
    // directory when given, otherwise into the manifest directory.
    let run_copy_dir = match (
        options.output.as_deref(),
        checked.plugins.manifest_dir.as_deref(),
    ) {
        (Some(output), _) => output
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(".")),
        (None, Some(dir)) => dir.to_path_buf(),
        (None, None) => PathBuf::from("."),
    };
    apply_checked_copy(&checked, &run_copy_dir)?;

    let status = Command::new(&executable)
        .args(&options.program_args)
        .status()
        .map_err(|err| format!("cannot run {}: {err}", executable.display()));
    let _ = fs::remove_dir_all(&temp_dir);

    let status = status?;
    Ok(status
        .code()
        .map(|code| code.clamp(0, 255) as u8)
        .unwrap_or(1))
}

struct TestSuite {
    file: PathBuf,
    loaded: Option<module::Loaded>,
    table: TypeTable,
    names: Vec<String>,
}

fn run_test(paths: &[String], options: &Options) -> Result<u8, String> {
    if let Some(code) = rebuild_runtime_if_requested(options)? {
        return Ok(code);
    }
    reject_cross_execution("test", options)?;
    let test_format = TestFormat::parse(options.format.as_deref().unwrap_or("tap"))?;
    let files = collect_tess_files(paths)?;
    if files.is_empty() {
        return Err("no `.tess` files found".to_string());
    }
    let roots = stdlib_roots(options)?;

    let mut suites: Vec<TestSuite> = Vec::new();
    let mut reported_failures = 0usize;
    let mut total_tests = 0usize;

    for file in &files {
        let display = file.to_string_lossy().to_string();
        let loaded = match module::load_graph(file, &roots) {
            Ok(loaded) => loaded,
            Err(message) => return Err(message),
        };
        let (loaded, table, diagnostics) =
            analyze_loaded(loaded, &std::collections::HashSet::new());
        let errors = print_module_diagnostics(&diagnostics, &loaded.graph, options.json);
        if errors > 0 {
            reported_failures += 1;
            if matches!(test_format, TestFormat::Tap) {
                total_tests += 1;
                suites.push(TestSuite {
                    file: file.clone(),
                    loaded: None,
                    table: TypeTable::default(),
                    names: vec![format!("{display}: compile error")],
                });
            }
            continue;
        }
        let names: Vec<String> = loaded
            .graph
            .lowered
            .decls
            .iter()
            .filter_map(|decl| match decl {
                crate::ast::Decl::Test(test) => Some(test.description.clone()),
                _ => None,
            })
            .collect();
        total_tests += names.len();
        if !names.is_empty() {
            suites.push(TestSuite {
                file: file.clone(),
                loaded: Some(loaded),
                table,
                names,
            });
        }
    }

    if matches!(test_format, TestFormat::Tap) {
        println!("TAP version 13");
        println!("1..{total_tests}");
    }

    let mut index = 0usize;
    let mut failed = reported_failures;
    for suite in &suites {
        let Some(loaded) = &suite.loaded else {
            for name in &suite.names {
                index += 1;
                emit_test_line(test_format, &suite.file, index, name, false, 1);
            }
            continue;
        };
        if suite.table.is_empty() {
            for name in &suite.names {
                index += 1;
                emit_test_line(test_format, &suite.file, index, name, false, 1);
            }
            continue;
        }

        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let temp_dir = env::temp_dir().join(format!("tess-test-{}-{stamp}", std::process::id()));
        fs::create_dir_all(&temp_dir)
            .map_err(|err| format!("cannot create {}: {err}", temp_dir.display()))?;
        let executable = temp_dir.join(if cfg!(windows) { "tests.exe" } else { "tests" });
        let mut build_options = linked_codegen_options(
            options,
            &suite.file,
            &loaded.graph.module_ids,
            &PluginContext::default(),
        )?;
        build_options.extern_imports = loaded.graph.lowered.extern_imports();
        let build = codegen::build_test_executable_with(
            &loaded.graph.lowered,
            &suite.table,
            &suite.file,
            &executable,
            options.emit_asm,
            &build_options,
        );
        if let Err(error) = build {
            let _ = fs::remove_dir_all(&temp_dir);
            match error {
                BuildError::Diagnostics(diagnostics) => {
                    let mapped = diagnostics
                        .into_iter()
                        .map(|diagnostic| loaded.graph.map_lowered_diagnostic(diagnostic))
                        .collect::<Vec<_>>();
                    print_module_diagnostics(&mapped, &loaded.graph, options.json);
                }
                BuildError::Message(message) => return Err(message),
            }
            for name in &suite.names {
                index += 1;
                failed += 1;
                emit_test_line(test_format, &suite.file, index, name, false, 1);
            }
            continue;
        }

        for (case, name) in suite.names.iter().enumerate() {
            let output = Command::new(&executable)
                .arg(case.to_string())
                .output()
                .map_err(|err| format!("cannot run {}: {err}", executable.display()))?;
            let passed = output.status.success();
            index += 1;
            if !passed {
                failed += 1;
            }
            emit_test_line(
                test_format,
                &suite.file,
                index,
                name,
                passed,
                output.status.code().unwrap_or(1),
            );
            if !passed && matches!(test_format, TestFormat::Tap) {
                let stderr = String::from_utf8_lossy(&output.stderr);
                for line in stderr.lines() {
                    println!("  # {line}");
                }
            }
        }
        let _ = fs::remove_dir_all(&temp_dir);
    }

    Ok(if failed == 0 { 0 } else { 1 })
}

fn emit_test_line(
    format: TestFormat,
    file: &Path,
    index: usize,
    name: &str,
    passed: bool,
    code: i32,
) {
    match format {
        TestFormat::Tap => {
            let status = if passed { "ok" } else { "not ok" };
            println!("{status} {index} - {name}");
        }
        TestFormat::Json => {
            println!(
                "{{\"file\":{},\"index\":{index},\"name\":{},\"status\":{},\"exit\":{code}}}",
                json::quoted(&file.to_string_lossy()),
                json::quoted(name),
                json::quoted(if passed { "ok" } else { "failed" }),
            );
        }
    }
}

/// Codegen options for the default self-hosted link path (v0.5 M22D): the
/// runtime archive is resolved (and rebuilt when stale) before codegen.
fn linked_codegen_options(
    options: &Options,
    source_path: &Path,
    module_ids: &HashMap<String, u32>,
    plugins: &PluginContext,
) -> Result<CodegenOptions, String> {
    let archive = ensure_runtime_archive(options)?;
    Ok(CodegenOptions {
        runtime_archive: Some(archive),
        ..codegen_options(options, source_path, module_ids, plugins)
    })
}

fn codegen_options(
    options: &Options,
    source_path: &Path,
    module_ids: &HashMap<String, u32>,
    plugins: &PluginContext,
) -> CodegenOptions {
    CodegenOptions {
        debug: options.debug,
        json_errors: options.json_errors,
        source_file: source_path.to_string_lossy().to_string(),
        link_args: options.link_args.clone(),
        link_objects: options.link_objects.clone(),
        cdylib: false,
        module_ids: module_ids.clone(),
        extern_symbols: plugins.externs.clone(),
        plugin: plugins
            .mode
            .filter(|_| !plugins.specs.is_empty())
            .map(|mode| crate::bridge::PluginBuild {
                mode,
                specs: plugins.specs.clone(),
            }),
        runtime_archive: None,
        extern_imports: Vec::new(),
        target: options.target.clone(),
    }
}

fn run_stdlib(paths: &[String], options: &Options) -> Result<u8, String> {
    let roots = stdlib_roots(options)?;
    if paths.is_empty() {
        println!("stdlib roots ({}):", roots.dirs.len());
        let label = match roots.source {
            module::StdlibRootSource::Cli => "--stdlib-dir",
            module::StdlibRootSource::Env => "TESS_STDLIB",
            module::StdlibRootSource::None => "none",
        };
        for (index, dir) in roots.dirs.iter().enumerate() {
            println!("{}  {}  [{label}]", index + 1, dir.display());
        }
        return Ok(0);
    }
    if paths.len() != 1 {
        return Err("stdlib expects at most one `std::<name>` query".to_string());
    }
    let query = &paths[0];
    let Some(name) = query.strip_prefix("std::") else {
        return Err(format!("expected `std::<name>`, found `{query}`"));
    };
    if name.is_empty() || name.contains("::") {
        return Err(format!("expected `std::<name>`, found `{query}`"));
    }
    match module::resolve_stdlib(name, &roots) {
        module::StdlibResolution::Builtin => {
            println!("{query} -> builtin");
            Ok(0)
        }
        module::StdlibResolution::File(path) => {
            println!("{query} -> {}", path.display());
            Ok(0)
        }
        module::StdlibResolution::Missing => {
            println!("{query} -> missing");
            Ok(1)
        }
        module::StdlibResolution::Ambiguous(hits) => {
            let list = hits
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            println!("{query} -> ambiguous: {list}");
            Ok(1)
        }
    }
}

fn run_fmt(paths: &[String], options: &Options) -> Result<u8, String> {
    let files = collect_tess_files(paths)?;
    if files.is_empty() {
        return Err("no `.tess` files found".to_string());
    }
    let mut changed = 0usize;
    let mut errors = 0usize;
    for file in &files {
        let display = file.to_string_lossy().to_string();
        let source =
            fs::read_to_string(file).map_err(|err| format!("cannot read {display}: {err}"))?;
        match fmt::format_source(&source) {
            Ok(formatted) => {
                if formatted != source {
                    changed += 1;
                    if options.check {
                        println!("{display}");
                    } else {
                        fs::write(file, formatted)
                            .map_err(|err| format!("cannot write {display}: {err}"))?;
                        println!("formatted {display}");
                    }
                }
            }
            Err(diagnostics) => {
                errors += 1;
                print_diagnostics(&diagnostics, &display, &source, options.json);
            }
        }
    }
    if errors > 0 {
        return Ok(1);
    }
    if options.check && changed > 0 {
        return Ok(1);
    }
    Ok(0)
}

fn run_doc(paths: &[String], options: &Options) -> Result<u8, String> {
    let format = match options.format.as_deref().unwrap_or("md") {
        "md" | "markdown" => doc::DocFormat::Markdown,
        "html" => doc::DocFormat::Html,
        other => return Err(format!("unknown doc format `{other}`")),
    };
    let files = collect_tess_files(paths)?;
    if files.is_empty() {
        return Err("no `.tess` files found".to_string());
    }
    let mut rendered: Vec<(PathBuf, String)> = Vec::new();
    let mut errors = 0usize;
    for file in &files {
        let display = file.to_string_lossy().to_string();
        let source =
            fs::read_to_string(file).map_err(|err| format!("cannot read {display}: {err}"))?;
        let module = file
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("module");
        match doc::generate(&source, module, format) {
            Ok(text) => rendered.push((file.clone(), text)),
            Err(diagnostics) => {
                errors += 1;
                print_diagnostics(&diagnostics, &display, &source, options.json);
            }
        }
    }
    if errors > 0 {
        return Ok(1);
    }
    let extension = match format {
        doc::DocFormat::Markdown => "md",
        doc::DocFormat::Html => "html",
    };
    match &options.output {
        Some(dir) => {
            fs::create_dir_all(dir)
                .map_err(|err| format!("cannot create {}: {err}", dir.display()))?;
            for (file, text) in &rendered {
                let name = file
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or("module");
                let target = dir.join(format!("{name}.{extension}"));
                fs::write(&target, text)
                    .map_err(|err| format!("cannot write {}: {err}", target.display()))?;
                println!("wrote {}", target.display());
            }
        }
        None => {
            for (_, text) in &rendered {
                println!("{text}");
            }
        }
    }
    Ok(0)
}

fn run_dap(paths: &[String], options: &Options) -> Result<u8, String> {
    let source = match paths.len() {
        0 => None,
        1 => Some(PathBuf::from(&paths[0])),
        _ => return Err("dap expects at most one source file".to_string()),
    };
    if let Some(path) = &source {
        if !path.is_file() {
            return Err(format!("not a source file: {}", path.display()));
        }
    }
    dap::run(&dap::DapOptions {
        source,
        program_args: options.program_args.clone(),
        stdlib_roots: stdlib_roots(options)?,
    })
}

// ---------------------------------------------------------------------------
// M10/M11: dynamic-library commands
// ---------------------------------------------------------------------------

struct LibProject {
    manifest_path: PathBuf,
    manifest_dir: PathBuf,
    manifest: abi::Manifest,
    source_path: PathBuf,
    source: String,
    program: crate::ast::Program,
    table: TypeTable,
    module_ids: HashMap<String, u32>,
    exports: Vec<abi::ExportInfo>,
    structs: Vec<abi::StructLayout>,
    /// Source files of the module graph, relative to the root's directory
    /// (used by `.tlb` standalone plugin library builds).
    sources: Vec<(String, String)>,
}

fn default_manifest(options: &Options) -> PathBuf {
    options
        .manifest
        .clone()
        .unwrap_or_else(|| PathBuf::from("tess.toml"))
}

fn load_lib_project(options: &Options) -> Result<(LibProject, Vec<abi::AbiDiagnostic>), String> {
    load_lib_project_with_plugins(options, None)
}

/// v0.6.14: load a `[lib]` project, optionally with the dependency bundle of a
/// standalone plugin library build (`build --plugin-mode=dynamic <[lib] root>`).
/// When a bundle is present its plugin definitions are registered in the
/// module graph, extern bridge names come from the resolved module keys, and
/// static dependency sources are collected under `deps/<alias>/`.
fn load_lib_project_with_plugins(
    options: &Options,
    mut bundle: Option<&mut PluginDepBundle>,
) -> Result<(LibProject, Vec<abi::AbiDiagnostic>), String> {
    let manifest_path = default_manifest(options);
    let manifest_display = manifest_path.to_string_lossy().to_string();
    if !manifest_path.is_file() {
        return Err(format!(
            "manifest not found: {manifest_display} (pass --manifest <path>)"
        ));
    }
    let manifest_source = fs::read_to_string(&manifest_path)
        .map_err(|err| format!("cannot read {manifest_display}: {err}"))?;
    let (manifest, mut diagnostics) = abi::parse_manifest(&manifest_source, &manifest_display);
    let manifest = manifest.unwrap_or(abi::Manifest {
        package_name: None,
        package_version: None,
        package_plugins_dir: None,
        lib: None,
        build: None,
        plugins: Vec::new(),
    });
    let manifest_dir = manifest_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    let Some(lib) = manifest.lib.clone() else {
        diagnostics.push(abi::AbiDiagnostic {
            diagnostic: crate::diagnostic::Diagnostic::error(
                "E9006",
                "missing `[lib]` section",
                crate::span::Span::default(),
            ),
            file: manifest_display,
            source: manifest_source,
        });
        let empty = crate::ast::Program {
            decls: Vec::new(),
            span: crate::span::Span::default(),
        };
        return Ok((
            LibProject {
                manifest_path,
                manifest_dir: manifest_dir.clone(),
                manifest,
                source_path: manifest_dir.join("missing.tess"),
                source: String::new(),
                program: empty,
                table: TypeTable::default(),
                module_ids: HashMap::new(),
                exports: Vec::new(),
                structs: Vec::new(),
                sources: Vec::new(),
            },
            diagnostics,
        ));
    };

    let Some(source_path) = abi::root_path(&manifest_dir, &lib) else {
        diagnostics.push(abi::AbiDiagnostic {
            diagnostic: crate::diagnostic::Diagnostic::error(
                "E9006",
                format!(
                    "`[lib] root` not found: {}",
                    lib.root.clone().unwrap_or_default()
                ),
                crate::span::Span::default(),
            ),
            file: manifest_display,
            source: manifest_source,
        });
        let empty = crate::ast::Program {
            decls: Vec::new(),
            span: crate::span::Span::default(),
        };
        return Ok((
            LibProject {
                manifest_path,
                manifest_dir: manifest_dir.clone(),
                manifest,
                source_path: manifest_dir.join("missing.tess"),
                source: String::new(),
                program: empty,
                table: TypeTable::default(),
                module_ids: HashMap::new(),
                exports: Vec::new(),
                structs: Vec::new(),
                sources: Vec::new(),
            },
            diagnostics,
        ));
    };

    let source_display = source_path.to_string_lossy().to_string();
    let source = fs::read_to_string(&source_path)
        .map_err(|err| format!("cannot read {source_display}: {err}"))?;
    let roots = stdlib_roots(options)?;
    let plugin_defs: Vec<module::PluginModuleDef> = bundle
        .as_ref()
        .map(|bundle| bundle.defs.clone())
        .unwrap_or_default();
    let static_roots: Vec<(String, PathBuf)> = bundle
        .as_ref()
        .map(|bundle| bundle.static_roots.clone())
        .unwrap_or_default();
    let (loaded, ids) = if plugin_defs.is_empty() {
        (
            module::load_graph(&source_path, &roots)?,
            module::PluginModuleIds::default(),
        )
    } else {
        module::load_graph_with_plugins(&source_path, &roots, &plugin_defs)?
    };
    // Resolve synthetic API keys before checking semantic calls so plugin
    // extern names match what the module loader generated.
    let externs: std::collections::HashSet<String> = match bundle.as_deref_mut() {
        Some(bundle) => {
            for dep in &mut bundle.specs {
                if let Some(key) = ids.api_keys.get(&dep.alias) {
                    dep.api_key = key.clone();
                }
                if let Some(key) = ids.source_keys.get(&dep.alias) {
                    dep.source_key = key.clone();
                }
            }
            crate::plugin::extern_symbols(&bundle.specs)
                .keys()
                .cloned()
                .collect()
        }
        None => std::collections::HashSet::new(),
    };
    let mut module_diagnostics = loaded.diagnostics.clone();
    for entry in &module_diagnostics {
        let unit = loaded.graph.unit(entry.unit);
        diagnostics.push(abi::AbiDiagnostic {
            diagnostic: entry.diagnostic.clone(),
            file: unit.display.clone(),
            source: unit.source.clone(),
        });
    }
    let load_errors = module_diagnostics
        .iter()
        .any(|entry| matches!(entry.diagnostic.severity, Severity::Error));
    let mut table = TypeTable::default();
    if !load_errors {
        let (semantic, typed) =
            crate::check::check_program_typed_with(&loaded.graph.lowered, &externs);
        table = typed;
        module_diagnostics = semantic
            .into_iter()
            .map(|diagnostic| loaded.graph.map_lowered_diagnostic(diagnostic))
            .collect();
        for entry in &module_diagnostics {
            let unit = loaded.graph.unit(entry.unit);
            diagnostics.push(abi::AbiDiagnostic {
                diagnostic: entry.diagnostic.clone(),
                file: unit.display.clone(),
                source: unit.source.clone(),
            });
        }
    }
    // Manifest diagnostics are reported by `validate_lib` / the caller; only
    // source/load/check errors suppress signature validation here.
    let analysis_errors = module_diagnostics
        .iter()
        .any(|entry| matches!(entry.diagnostic.severity, Severity::Error));
    let sources = if static_roots.is_empty() {
        collect_plugin_sources(&loaded.graph, &source_path)
    } else {
        collect_plugin_sources_with_deps(&loaded.graph, &source_path, &static_roots)
    };
    if analysis_errors {
        return Ok((
            LibProject {
                manifest_path,
                manifest_dir,
                manifest,
                source_path,
                source,
                program: loaded.graph.lowered,
                table,
                module_ids: loaded.graph.module_ids,
                exports: Vec::new(),
                structs: Vec::new(),
                sources,
            },
            diagnostics,
        ));
    }

    let (exports, structs, mut signature_diagnostics) = abi::validate_lib(
        &manifest,
        &loaded.graph.lowered,
        &manifest_display,
        &manifest_source,
        &source_display,
        &source,
    );
    diagnostics.append(&mut signature_diagnostics);

    Ok((
        LibProject {
            manifest_path,
            manifest_dir,
            manifest,
            source_path,
            source,
            program: loaded.graph.lowered,
            table,
            module_ids: loaded.graph.module_ids,
            exports,
            structs,
            sources,
        },
        diagnostics,
    ))
}

fn print_abi_diagnostics(diagnostics: &[abi::AbiDiagnostic], json: bool) -> usize {
    let mut errors = 0usize;
    for diagnostic in diagnostics {
        if matches!(diagnostic.diagnostic.severity, Severity::Error) {
            errors += 1;
        }
        print_diagnostics(
            std::slice::from_ref(&diagnostic.diagnostic),
            &diagnostic.file,
            &diagnostic.source,
            json,
        );
    }
    errors
}

fn host_only_target(operation: &str, options: &Options) -> Result<(), String> {
    let target = crate::target::TargetSpec::resolve(options.target.as_deref())?;
    if !target.is_host() {
        return Err(format!(
            "E4020: `{operation}` targets the host `{}` only (requested `{}`)",
            crate::target::TargetSpec::host_triple(),
            target.triple
        ));
    }
    Ok(())
}

/// `run`/`test` execute the produced binary, which is only possible for the
/// host target; cross-target execution fails closed with `E4020` (exit 2).
fn reject_cross_execution(operation: &str, options: &Options) -> Result<(), String> {
    let target = crate::target::TargetSpec::resolve(options.target.as_deref())?;
    if !target.is_host() {
        return Err(format!(
            "E4020: `{operation}` cannot execute a cross-target binary for `{}` on host `{}`; use `build --target` to produce it",
            target.triple,
            crate::target::TargetSpec::host_triple()
        ));
    }
    Ok(())
}

fn run_targets() -> Result<u8, String> {
    print!("{}", crate::target::supported_targets_listing());
    Ok(0)
}

fn run_check_lib(options: &Options) -> Result<u8, String> {
    let (project, diagnostics) = load_lib_project(options)?;
    let errors = print_abi_diagnostics(&diagnostics, options.json);
    let _ = project.manifest_path;
    if errors > 0 {
        return Ok(1);
    }
    if !options.json {
        println!("checked 1 lib file(s): no errors");
    }
    Ok(0)
}

fn library_extension() -> &'static str {
    crate::target::TargetSpec::host().library_ext()
}

fn run_build_lib(options: &Options) -> Result<u8, String> {
    host_only_target("build --lib", options)?;
    let (project, diagnostics) = load_lib_project(options)?;
    let errors = print_abi_diagnostics(&diagnostics, options.json);
    if errors > 0 {
        return Ok(1);
    }
    validate_copy_entries(&project.manifest_dir, &project.manifest)?;

    let artifacts = abi::generate_artifacts(
        &project.manifest,
        project.exports.clone(),
        project.structs.clone(),
    );
    let dist_root = options
        .output
        .clone()
        .unwrap_or_else(|| project.manifest_dir.join("dist"));
    let lib_dir = dist_root.join(&artifacts.package_name);
    fs::create_dir_all(&lib_dir)
        .map_err(|err| format!("cannot create {}: {err}", lib_dir.display()))?;

    let abi_header_path = dist_root.join("tess_abi.h");
    let header_path = lib_dir.join(&artifacts.header_file_name);
    let manifest_json_path = lib_dir.join(&artifacts.manifest_file_name);
    fs::write(&abi_header_path, &artifacts.abi_header)
        .map_err(|err| format!("cannot write {}: {err}", abi_header_path.display()))?;
    fs::write(&header_path, &artifacts.header)
        .map_err(|err| format!("cannot write {}: {err}", header_path.display()))?;
    fs::write(&manifest_json_path, &artifacts.manifest_json)
        .map_err(|err| format!("cannot write {}: {err}", manifest_json_path.display()))?;

    let lib_path = lib_dir.join(format!(
        "{}.{}",
        artifacts.package_name,
        library_extension()
    ));

    let codegen_options = CodegenOptions {
        debug: options.debug,
        json_errors: options.json_errors,
        source_file: project.source_path.to_string_lossy().to_string(),
        link_args: options.link_args.clone(),
        link_objects: Vec::new(),
        cdylib: true,
        module_ids: project.module_ids.clone(),
        extern_symbols: HashMap::new(),
        plugin: None,
        runtime_archive: None,
        extern_imports: project.program.extern_imports(),
        target: None,
    };

    match codegen::build_shared_library_typed_with(
        &project.program,
        &project.table,
        &project.source_path,
        &lib_path,
        options.emit_asm,
        &codegen_options,
        &artifacts,
    ) {
        Ok(output) => {
            println!("built {}", output.display());
            println!("emitted {}", header_path.display());
            println!("emitted {}", manifest_json_path.display());
            apply_copy_entries(&project.manifest_dir, &project.manifest, &lib_dir)?;
            Ok(0)
        }
        Err(BuildError::Diagnostics(diagnostics)) => {
            print_diagnostics(
                &diagnostics,
                &project.source_path.to_string_lossy(),
                &project.source,
                options.json,
            );
            Ok(1)
        }
        Err(BuildError::Message(message)) => Err(message),
    }
}

fn run_abi(paths: &[String], options: &Options) -> Result<u8, String> {
    let Some(action) = paths.first() else {
        return Err("usage: tessrc abi <verify|diff> <file>...".to_string());
    };
    match action.as_str() {
        "verify" => {
            let Some(file) = paths.get(1) else {
                return Err("usage: tessrc abi verify <file.tessabi.json>".to_string());
            };
            let text =
                fs::read_to_string(file).map_err(|err| format!("cannot read {file}: {err}"))?;
            if let Some(library) = &options.library {
                return verify_with_library(&text, library);
            }
            let outcome = abi::verify_manifest_json(&text);
            if outcome.ok {
                println!("{}", outcome.message);
                Ok(0)
            } else {
                eprintln!("abi verify: {}", outcome.message);
                Ok(1)
            }
        }
        "diff" => {
            if paths.len() != 3 {
                return Err("usage: tessrc abi diff <a.json> <b.json>".to_string());
            }
            let left = fs::read_to_string(&paths[1])
                .map_err(|err| format!("cannot read {}: {err}", paths[1]))?;
            let right = fs::read_to_string(&paths[2])
                .map_err(|err| format!("cannot read {}: {err}", paths[2]))?;
            match abi::diff_manifests(&left, &right) {
                Ok(outcome) if outcome.differences.is_empty() => {
                    println!("no differences");
                    Ok(0)
                }
                Ok(outcome) => {
                    for difference in outcome.differences {
                        println!("{difference}");
                    }
                    Ok(1)
                }
                Err(message) => {
                    eprintln!("abi diff: {message}");
                    Ok(2)
                }
            }
        }
        other => Err(format!(
            "unknown abi action `{other}` (expected `verify` or `diff`)"
        )),
    }
}

/// Statically cross-check a manifest against an ELF shared object (v0.5 M22I)
/// or a Windows PE32+ DLL (v0.5 M22N). The image is read, never executed or
/// loaded, and no C compiler is required.
fn verify_with_library(manifest_text: &str, library: &Path) -> Result<u8, String> {
    let contract = match abi::parse_contract_json(manifest_text) {
        Ok(contract) => contract,
        Err(message) => {
            eprintln!("abi verify: {message}");
            return Ok(1);
        }
    };
    let bytes = match fs::read(library) {
        Ok(bytes) => bytes,
        Err(err) => {
            eprintln!("abi verify: cannot read `{}`: {err}", library.display());
            return Ok(2);
        }
    };
    // Dispatch by image magic: `MZ` selects the PE32+ reader (M22N), anything
    // else keeps the ELF `ET_DYN` path (M22I). Both feed the same neutral
    // contract check; unsupported images fail closed with exit code 2.
    let outcome = if bytes.starts_with(b"MZ") {
        match crate::obj::pe::read_dynamic(&bytes) {
            Ok(image) => abi::verify_contract_in_pe_image(&contract, &image),
            Err(message) => {
                eprintln!(
                    "abi verify: cannot inspect `{}`: {message}",
                    library.display()
                );
                return Ok(2);
            }
        }
    } else {
        match crate::obj::elf::read_dynamic(&bytes) {
            Ok(image) => abi::verify_contract_in_image(&contract, &image),
            Err(message) => {
                eprintln!(
                    "abi verify: cannot inspect `{}`: {message}",
                    library.display()
                );
                return Ok(2);
            }
        }
    };
    if outcome.ok {
        println!("{}", outcome.message);
        Ok(0)
    } else {
        eprintln!("abi verify: {}", outcome.message);
        Ok(1)
    }
}

fn single_source(paths: &[String]) -> Result<PathBuf, String> {
    if paths.len() != 1 {
        return Err("build/run expect exactly one source file".to_string());
    }
    let path = PathBuf::from(&paths[0]);
    if !path.is_file() {
        return Err(format!("not a source file: {}", path.display()));
    }
    if path.extension().and_then(|ext| ext.to_str()) != Some("tess") {
        return Err(format!("expected a `.tess` file: {}", path.display()));
    }
    Ok(path)
}

fn print_diagnostics(
    diagnostics: &[crate::diagnostic::Diagnostic],
    display: &str,
    source: &str,
    json: bool,
) -> usize {
    let mut errors = 0usize;
    for diagnostic in diagnostics {
        if matches!(diagnostic.severity, Severity::Error) {
            errors += 1;
        }
        if json {
            println!("{}", diagnostic.to_json(display));
        } else {
            print!("{}", diagnostic.render_human(display, source));
        }
    }
    errors
}

fn parse_diagnostics_format(value: &str) -> Result<bool, String> {
    match value {
        "json" | "jsonl" => Ok(true),
        "human" | "text" | "pretty" => Ok(false),
        other => Err(format!("unknown diagnostics format `{other}`")),
    }
}

fn collect_tess_files(paths: &[String]) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    for raw in paths {
        let path = Path::new(raw);
        if !path.exists() {
            return Err(format!("path not found: {raw}"));
        }
        if path.is_file() {
            files.push(path.to_path_buf());
        } else if path.is_dir() {
            collect_dir(path, &mut files)?;
        }
    }
    files.sort();
    files.dedup();
    Ok(files)
}

fn collect_dir(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir)
        .map_err(|err| format!("cannot read directory {}: {err}", dir.display()))?;
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_dir(&path, out)?;
        } else if path.extension().is_some_and(|ext| ext == "tess") {
            out.push(path);
        }
    }
    Ok(())
}

fn print_help() {
    println!(
        "tessrc {VERSION} — Tess compiler (M0-M24, MIR backend)

         Usage:
           tessrc check [--diagnostics=json|human] [--syntax-only] <file-or-directory>...
           tessrc build [-o <output>] [--target <triple>] [--link-object <path>]... [--emit-asm] [--emit-mir] [--emit-mb] [--emit-obj]
                       [--no-link] [--rebuild-runtime] [--debug] [--json-errors] [--manifest <path>]
                       [--plugin-mode=dynamic|static] <file.tess|file.mir|file.mb>
           tessrc run [--debug] [--json-errors] [--manifest <path>]
                     [--plugin-mode=dynamic|static] <file.tess> [-- <program args>...]
           tessrc test [--format=tap|json] <file-or-directory>...
           tessrc targets
           tessrc fmt [--check] <file-or-directory>...
           tessrc doc [--format=md|html] [-o <dir>] <file-or-directory>...
           tessrc dap [<file.tess>] [-- <program args>...]
           tessrc check --lib [--manifest <path>]
           tessrc build --lib [--manifest <path>] [-o <dir>]
           tessrc abi verify <file.tessabi.json> [--library <path>]
           tessrc abi diff <a.json> <b.json>
           tessrc build-runtime [--target <triple>] [-o <archive>]
           tessrc link [-o <output>] [--entry <symbol>] [--target <triple>]
                      [--shared] [--export <symbol>]... [--print-map] <object-or-archive>...
           tessrc res [-o <output.obj>] <script.rc>

         Options:
           -h, --help              Print this help
           -V, --version           Print version
           --diagnostics=json      Emit diagnostics as JSON Lines (§7.3)
           --diagnostics=human     Emit human-readable diagnostics (default)
           --syntax-only           Only lex and parse (skip M1 semantic checks)
           -o, --output <path>     Output path for `build` or output directory for `doc`
           --link-object <path>    Extra object merged by the self-hosted linker (e.g. `tessrc res` output)
           --link-arg <arg>        Legacy `cc` link argument; rejected with E4020 by the self-hosted linker
           --emit-asm              Also write the generated x86-64 assembly (`.s`)
           --emit-mir              Also write the target-independent MIR (`.mir`, M18)
           --emit-mb               Also write the compressed binary MIR (`.mb`, v0.6.5)
           --emit-obj              Also write the object file (`.o`/`.obj`, M20)
           --no-link               Stop after the highest requested artifact (`--emit-*`)
           --rebuild-runtime       Rebuild `runtime/prebuilt/<triple>/libtessrt.a` first (M21F/M21H)
           --debug                 Emit DWARF line/info tables (`.eh_frame` on ELF; PE carries `.debug_*`)
           --json-errors           Report runtime panics as JSON Lines (§7.3)
           --check                 `fmt`: report files that would change, exit 1
           --format=tap|json       Test report format (default tap)
           --format=md|html        Documentation format for `doc` (default md)
           --lib                    Build/check a cdylib from `tess.toml`
           --manifest <path>        Manifest path for `--lib` or host plugins (default `tess.toml`)
           --plugin-mode=MODE       `build`/`run`: dynamic|static (overrides `[build] plugin-mode`); `build --plugin-mode=dynamic <plugin-source.tess>` writes `<stem>.tlb`
           --library <path>         `abi verify`: statically read ELF `.so` or PE DLL exports (M22I/M22N)
           --target <triple>        `build`/`build-runtime`/`link`: target triple (`x86_64-unknown-linux-gnu` or `x86_64-pc-windows-msvc`; default host; cross-OS builds supported; `run`/`test` accept the host only)
           --entry <symbol>         `link`: entry symbol (default `_start`; DLLs have no default entry, M22A/M22K)
           --shared                 `link`: emit a Linux `.so` (`ET_DYN`, M22F) or Windows `.dll` (`IMAGE_FILE_DLL` + `.edata` exports, M22K)
           --export <symbol>        `link`: also export this symbol from an archive member (M22G/M23D)
           --print-map              `link`: print the resolved symbol map (M22A/M22J)
           -o, --output <path>      `res`: COFF `.rsrc` object (default `<script>.obj`, M22L)
"
    );
}
