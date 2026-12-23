//! Code generation for the v0.5 MIR backend (M19).
//!
//! The pipeline is:
//!
//! ```text
//! typed AST -> MIR (lower) -> x86-64 assembly -> self-hosted assembler/`tess-link`
//! ```
//!
//! No LLVM component is used: the assembly emitter lives in [`crate::backend`].
//! Executables are encoded with [`crate::asm`] and linked with [`crate::link`]
//! against the Tess runtime archive (`libtessrt.a` / `tessrt.lib`); the old
//! `as`+`cc` transition path and `runtime.c` were removed in v0.5 M24.
//!
//! `--emit-obj` (M20) bypasses the external assembler: [`crate::asm`] encodes
//! the emitted assembly directly and [`crate::obj`] writes an ELF64 or COFF x64
//! object.
//!
//! Scope of this first backend cut is documented in
//! `design/plan/v0.5升级计划.md` and the project README: core language
//! constructs that the M18 MIR lowering supports can be built and run;
//! `tessrc test` lowers test blocks to `tess_test_<n>` and emits a dispatch
//! wrapper (M22C). Since M22G cdylib builds are produced by [`crate::cdylib`]
//! with the self-hosted assembler and `tess-link --shared`; M22H generates the
//! plugin bridge in [`crate::bridge`]. Windows targets still fail with
//! explicit errors instead of falling back to any other backend.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::ast::Program;
use crate::backend;
use crate::check::TypeTable;
use crate::diagnostic::Diagnostic;
use crate::lower;

/// Error raised while lowering or building. It always carries either
/// structured diagnostics or a toolchain message.
#[derive(Debug)]
pub enum BuildError {
    Diagnostics(Vec<Diagnostic>),
    Message(String),
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BuildError::Diagnostics(diagnostics) => {
                write!(f, "{} code generation error(s)", diagnostics.len())
            }
            BuildError::Message(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for BuildError {}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Code generation switches.
///
/// The field set is kept stable so CLI/DAP call sites do not change; several
/// fields are only meaningful for the LLVM-era toolchain and are now unused.
#[derive(Debug, Clone, Default)]
pub struct CodegenOptions {
    /// Request a debug-friendly build (`-O0 -g` for the runtime).
    pub debug: bool,
    /// Report runtime panics as JSON Lines.
    pub json_errors: bool,
    /// Source file path used in diagnostics.
    pub source_file: String,
    /// Extra arguments forwarded verbatim to the link step.
    pub link_args: Vec<String>,
    /// Extra object files passed to the self-hosted linker (M24).
    ///
    /// `--link-arg` remains rejected with `E4020`; resource objects produced
    /// by `tessrc res` travel through this field instead.
    pub link_objects: Vec<PathBuf>,
    /// Emit a shared library (not supported by the current backend).
    pub cdylib: bool,
    /// v0.4 module key -> module id (reserved for the M20 backend).
    pub module_ids: HashMap<String, u32>,
    /// Compiler-injected extern name -> platform symbol mapping (M21A) and the
    /// plugin bridge symbol mapping (M22H).
    pub extern_symbols: HashMap<String, String>,
    /// Plugin bridge request (v0.5 M22H): mode plus validated specs.
    pub plugin: Option<crate::bridge::PluginBuild>,
    /// Runtime archive for the self-hosted link path (v0.5 M22D).
    ///
    /// [`build_executable_typed_with`] and [`build_test_executable_with`]
    /// assemble the program with the self-hosted encoder and link it with
    /// [`crate::link`] against this archive plus the platform entry shim.
    /// Since v0.5 M24 the transitional `as`+`cc` path and `runtime.c` no
    /// longer exist; a missing archive fails closed with `E4020`.
    pub runtime_archive: Option<PathBuf>,
    /// External symbols declared with `extern fn` (v0.6.1/v0.6.2), each with
    /// its optional declared library; forwarded to the linker's import
    /// allowlist.
    pub extern_imports: Vec<crate::ast::ExternImport>,
    /// Target triple selected with `--target` (v0.6.4). `None` selects the
    /// host target. The target drives the MIR `.target` line, the backend ABI,
    /// the object container format and the linker path.
    pub target: Option<String>,
}

impl CodegenOptions {
    /// Resolve the selected target triple into its [`crate::target::TargetSpec`].
    ///
    /// `None` means the host target; unknown triples fail closed with `E4020`.
    pub fn resolved_target(&self) -> Result<crate::target::TargetSpec, String> {
        crate::target::TargetSpec::resolve(self.target.as_deref())
    }
}

/// `generate_llvm` is retained for API compatibility. LLVM IR generation was
/// removed in v0.5 M19; callers receive a structured `E4008` diagnostic.
pub fn generate_llvm(program: &Program, _module_name: &str) -> Result<String, Vec<Diagnostic>> {
    Err(vec![Diagnostic::error(
        "E4008",
        "LLVM IR generation was removed in v0.5; use `--emit-mir` or `--emit-asm`",
        program.span,
    )])
}

/// Retained for API compatibility; see [`generate_llvm`].
pub fn generate_llvm_typed(
    program: &Program,
    module_name: &str,
    table: &TypeTable,
) -> Result<String, Vec<Diagnostic>> {
    generate_llvm_typed_with(program, module_name, table, &CodegenOptions::default())
}

/// Retained for API compatibility; see [`generate_llvm`].
pub fn generate_llvm_typed_with(
    program: &Program,
    _module_name: &str,
    _table: &TypeTable,
    _options: &CodegenOptions,
) -> Result<String, Vec<Diagnostic>> {
    Err(vec![Diagnostic::error(
        "E4008",
        "LLVM IR generation was removed in v0.5; use `--emit-mir` or `--emit-asm`",
        program.span,
    )])
}

/// Retained for API compatibility. The test runner is not implemented by the
/// MIR backend yet.
pub fn generate_test_runner(
    program: &Program,
    module_name: &str,
    table: &TypeTable,
) -> Result<String, Vec<Diagnostic>> {
    generate_test_runner_with(program, module_name, table, &CodegenOptions::default())
}

/// Generate the test-runner assembly unit (v0.5 M22C).
///
/// Mirrors [`generate_assembly`] for the `tessrc test` entry point: test blocks
/// become `tess_test_<index>` and the wrapper selects one through `argv[1]`.
pub fn generate_test_runner_with(
    program: &Program,
    _module_name: &str,
    table: &TypeTable,
    options: &CodegenOptions,
) -> Result<String, Vec<Diagnostic>> {
    let target = options
        .resolved_target()
        .map_err(|message| vec![Diagnostic::error("E4020", message, program.span)])?;
    let module = lower::lower_test_program(program, table, target.triple)?;
    let errors = module.verify();
    if !errors.is_empty() {
        let mut message = format!(
            "internal MIR verification failed ({} error(s)):",
            errors.len()
        );
        for error in errors.iter().take(8) {
            message.push_str("\n  ");
            message.push_str(&error.to_string());
        }
        return Err(vec![Diagnostic::error("E4008", message, program.span)]);
    }
    let test_count = program
        .decls
        .iter()
        .filter(|decl| matches!(decl, crate::ast::Decl::Test(_)))
        .count();
    backend::x86_64::emit_test_program_with_source(
        &module,
        options.json_errors,
        test_count,
        &options.source_file,
    )
    .map_err(|message| vec![Diagnostic::error("E4008", message, program.span)])
}

/// Generate x86-64 assembly for a typed program.
pub fn generate_assembly(
    program: &Program,
    table: &TypeTable,
    options: &CodegenOptions,
) -> Result<String, Vec<Diagnostic>> {
    let target = options
        .resolved_target()
        .map_err(|message| vec![Diagnostic::error("E4020", message, program.span)])?;
    let target_triple = target.triple;
    if options.plugin.is_some() && options.debug {
        return Err(vec![Diagnostic::error(
            "E4020",
            "debug information is not supported for plugin bridge builds yet (M22H)",
            program.span,
        )]);
    }
    let mut module = if options.debug {
        lower::lower_program_debug(program, table, target_triple)?
    } else if options.plugin.is_some() {
        let externs: std::collections::HashSet<String> =
            options.extern_symbols.keys().cloned().collect();
        lower::lower_program_with_externs(
            program,
            table,
            target_triple,
            &externs,
            &options.extern_symbols,
        )?
    } else {
        lower::lower_program(program, table, target_triple)?
    };
    let mut extra = String::new();
    if let Some(plugin) = &options.plugin {
        extra = crate::bridge::append(
            &mut module,
            plugin,
            program.span,
            target.is_windows(),
        )
        .map_err(|error| match error {
            BuildError::Diagnostics(diagnostics) => diagnostics,
            BuildError::Message(message) => {
                vec![Diagnostic::error("E4008", message, program.span)]
            }
        })?;
    }
    let errors = module.verify();
    if !errors.is_empty() {
        let mut message = format!(
            "internal MIR verification failed ({} error(s)):",
            errors.len()
        );
        for error in errors.iter().take(8) {
            message.push_str("\n  ");
            message.push_str(&error.to_string());
        }
        return Err(vec![Diagnostic::error("E4008", message, program.span)]);
    }
    let mut assembly = if options.debug {
        backend::x86_64::emit_program_debug(
            &module,
            options.json_errors,
            &options.source_file,
        )
    } else {
        backend::x86_64::emit_program_with_source(
            &module,
            options.json_errors,
            &options.source_file,
        )
    }
    .map_err(|message| vec![Diagnostic::error("E4008", message, program.span)])?;
    assembly.push_str(&extra);
    Ok(assembly)
}

/// Assemble `program` into an ELF64/COFF object without linking (M20).
pub fn emit_object_file(
    program: &Program,
    table: &TypeTable,
    output: &Path,
    options: &CodegenOptions,
) -> Result<PathBuf, BuildError> {
    let target = options.resolved_target().map_err(BuildError::Message)?;
    let assembly = generate_assembly(program, table, options).map_err(BuildError::Diagnostics)?;
    let (mut object, debug_info) =
        crate::asm::assemble_with_debug(&assembly, target.object_format)
            .map_err(|message| BuildError::Message(format!("tess-asm: error: {message}")))?;
    if options.debug {
        crate::debug::attach(&mut object, &debug_info)
            .map_err(|message| BuildError::Message(format!("tess-debug: error: {message}")))?;
    }
    let bytes = object
        .write()
        .map_err(|message| BuildError::Message(format!("tess-obj: error: {message}")))?;
    fs::write(output, bytes)
        .map_err(|err| BuildError::Message(format!("cannot write {}: {err}", output.display())))?;
    Ok(output.to_path_buf())
}

/// Write the generated assembly without assembling or linking (M20).
pub fn emit_assembly_file(
    program: &Program,
    table: &TypeTable,
    output: &Path,
    options: &CodegenOptions,
) -> Result<PathBuf, BuildError> {
    let assembly = generate_assembly(program, table, options).map_err(BuildError::Diagnostics)?;
    fs::write(output, assembly)
        .map_err(|err| BuildError::Message(format!("cannot write {}: {err}", output.display())))?;
    Ok(output.to_path_buf())
}

/// Build a native executable for `program` with default options.
pub fn build_executable(
    program: &Program,
    source_path: &Path,
    output: &Path,
    emit_asm: bool,
) -> Result<PathBuf, BuildError> {
    build_executable_typed(
        program,
        &TypeTable::default(),
        source_path,
        output,
        emit_asm,
    )
}

/// Build a native executable using a pre-computed type table.
pub fn build_executable_typed(
    program: &Program,
    table: &TypeTable,
    source_path: &Path,
    output: &Path,
    emit_asm: bool,
) -> Result<PathBuf, BuildError> {
    build_executable_typed_with(
        program,
        table,
        source_path,
        output,
        emit_asm,
        &CodegenOptions::default(),
    )
}

/// Generate x86-64 assembly from a parsed `.mir` program (v0.6.3).
///
/// The `.mir` text is already typed MIR, so the frontend/lowering is skipped;
/// the program is verified, checked against the host target and emitted
/// through the same backend used by `.tess` builds. Unsupported inputs fail
/// closed with an `E4020`/`E4008` message (the CLI maps it to exit code 2).
pub fn generate_assembly_from_mir(
    module: &crate::mir::MirProgram,
    options: &CodegenOptions,
) -> Result<String, String> {
    if options.debug {
        return Err("E4020: `--debug` is not supported for `.mir` inputs".to_string());
    }
    if options.plugin.is_some() {
        return Err("E4020: plugin builds are not supported for `.mir` inputs".to_string());
    }
    let target = options.resolved_target()?;
    if module.target != target.triple {
        return Err(format!(
            "E4020: `.mir` target `{}` does not match the selected target `{}`",
            module.target, target.triple
        ));
    }
    let errors = module.verify();
    if !errors.is_empty() {
        let mut message = format!(
            "E4008: MIR verification failed ({} error(s)):",
            errors.len()
        );
        for error in errors.iter().take(20) {
            message.push_str("\n  ");
            message.push_str(&error.to_string());
        }
        return Err(message);
    }
    backend::x86_64::emit_program_with_source(module, options.json_errors, &options.source_file)
        .map_err(|message| format!("E4008: {message}"))
}

/// Write assembly generated from a parsed `.mir` program (v0.6.3).
pub fn emit_assembly_file_from_mir(
    module: &crate::mir::MirProgram,
    output: &Path,
    options: &CodegenOptions,
) -> Result<PathBuf, BuildError> {
    let assembly = generate_assembly_from_mir(module, options).map_err(BuildError::Message)?;
    fs::write(output, assembly)
        .map_err(|err| BuildError::Message(format!("cannot write {}: {err}", output.display())))?;
    Ok(output.to_path_buf())
}

/// Assemble a parsed `.mir` program into an ELF64/COFF object (v0.6.3).
pub fn emit_object_file_from_mir(
    module: &crate::mir::MirProgram,
    output: &Path,
    options: &CodegenOptions,
) -> Result<PathBuf, BuildError> {
    let target = options.resolved_target().map_err(BuildError::Message)?;
    let assembly = generate_assembly_from_mir(module, options).map_err(BuildError::Message)?;
    let (object, _debug_info) =
        crate::asm::assemble_with_debug(&assembly, target.object_format)
            .map_err(|message| BuildError::Message(format!("tess-asm: error: {message}")))?;
    let bytes = object
        .write()
        .map_err(|message| BuildError::Message(format!("tess-obj: error: {message}")))?;
    fs::write(output, bytes)
        .map_err(|err| BuildError::Message(format!("cannot write {}: {err}", output.display())))?;
    Ok(output.to_path_buf())
}

/// Build a native executable from a parsed `.mir` program (v0.6.3).
pub fn build_executable_from_mir(
    module: &crate::mir::MirProgram,
    output: &Path,
    emit_asm: bool,
    options: &CodegenOptions,
) -> Result<PathBuf, BuildError> {
    if options.cdylib {
        return Err(BuildError::Message(
            "E4008: cdylib builds are not supported for `.mir` inputs".to_string(),
        ));
    }
    if options.runtime_archive.is_none() {
        return Err(BuildError::Message(
            "E4020: executable builds require the self-hosted runtime archive (`libtessrt.a` / `tessrt.lib`); \
             the `as`/`cc` and `runtime.c` fallback was removed in v0.5 M24"
                .to_string(),
        ));
    }
    let assembly = generate_assembly_from_mir(module, options).map_err(BuildError::Message)?;
    build_assembly(&assembly, output, emit_asm, options)
}

/// Build a native executable: MIR -> assembly -> `as` -> `cc`.
pub fn build_executable_typed_with(
    program: &Program,
    table: &TypeTable,
    _source_path: &Path,
    output: &Path,
    emit_asm: bool,
    options: &CodegenOptions,
) -> Result<PathBuf, BuildError> {
    if options.cdylib {
        return Err(BuildError::Message(
            "E4008: cdylib builds are not supported here; use `tessrc build --lib` (M22G)"
                .to_string(),
        ));
    }
    if options.runtime_archive.is_none() {
        return Err(BuildError::Message(
            "E4020: executable builds require the self-hosted runtime archive (`libtessrt.a` / `tessrt.lib`); \
             the `as`/`cc` and `runtime.c` fallback was removed in v0.5 M24"
                .to_string(),
        ));
    }
    let assembly = generate_assembly(program, table, options).map_err(BuildError::Diagnostics)?;
    build_assembly(&assembly, output, emit_asm, options)
}

/// Retained for API compatibility; LLVM IR generation was removed in v0.5.
/// Shared objects are produced by [`build_shared_library_typed_with`].
pub fn generate_library_ir(
    program: &Program,
    _module_name: &str,
    _table: &TypeTable,
    _options: &CodegenOptions,
) -> Result<String, Vec<Diagnostic>> {
    Err(vec![Diagnostic::error(
        "E4008",
        "LLVM IR generation was removed in v0.5; cdylibs are built with `tessrc build --lib` (M22G)",
        program.span,
    )])
}

/// Build a Linux x86-64 cdylib from the manifest's export contract (M22G).
///
/// The generated C ABI wrappers, `tess_abi_version` and `tess_abi_info` are
/// produced by [`crate::cdylib`] and linked with `tess-link --shared` against
/// `libtessrt.a`; no clang/LLVM/`as`/`cc` is invoked. `source_path` is kept for
/// call-site compatibility (diagnostics use [`CodegenOptions::source_file`]).
#[allow(clippy::too_many_arguments)]
pub fn build_shared_library_typed_with(
    program: &Program,
    table: &TypeTable,
    _source_path: &Path,
    output: &Path,
    emit_asm: bool,
    options: &CodegenOptions,
    artifacts: &crate::abi::AbiArtifacts,
) -> Result<PathBuf, BuildError> {
    crate::cdylib::build(program, table, output, emit_asm, options, artifacts)
}

/// Build a `tessrc test` executable with default options.
pub fn build_test_executable(
    program: &Program,
    table: &TypeTable,
    source_path: &Path,
    output: &Path,
    emit_asm: bool,
) -> Result<PathBuf, BuildError> {
    build_test_executable_with(
        program,
        table,
        source_path,
        output,
        emit_asm,
        &CodegenOptions {
            source_file: source_path.to_string_lossy().to_string(),
            ..CodegenOptions::default()
        },
    )
}

/// Build a `tessrc test` executable (v0.5 M22C).
///
/// Root-module `test` blocks are lowered to `tess_test_<index>` in source
/// order and the backend emits a `main` that dispatches `argv[1]`. The CLI
/// keeps one subprocess per case and the existing TAP/JSON summaries.
pub fn build_test_executable_with(
    program: &Program,
    table: &TypeTable,
    _source_path: &Path,
    output: &Path,
    emit_asm: bool,
    options: &CodegenOptions,
) -> Result<PathBuf, BuildError> {
    if options.cdylib || options.plugin.is_some() {
        return Err(BuildError::Message(
            "E4008: plugin/cdylib test builds are not supported by the MIR backend yet".to_string(),
        ));
    }
    let test_count = program
        .decls
        .iter()
        .filter(|decl| matches!(decl, crate::ast::Decl::Test(_)))
        .count();
    let target = options
        .resolved_target()
        .map_err(|message| BuildError::Message(message))?;
    let module = if options.debug {
        lower::lower_test_program_debug(program, table, target.triple)
    } else {
        lower::lower_test_program(program, table, target.triple)
    }
    .map_err(BuildError::Diagnostics)?;
    let errors = module.verify();
    if !errors.is_empty() {
        let mut message = format!(
            "internal MIR verification failed ({} error(s)):",
            errors.len()
        );
        for error in errors.iter().take(8) {
            message.push_str("\n  ");
            message.push_str(&error.to_string());
        }
        return Err(BuildError::Diagnostics(vec![Diagnostic::error(
            "E4008",
            message,
            program.span,
        )]));
    }
    let assembly = if options.debug {
        backend::x86_64::emit_test_program_debug(
            &module,
            options.json_errors,
            test_count,
            &options.source_file,
        )
    } else {
        backend::x86_64::emit_test_program_with_source(
            &module,
            options.json_errors,
            test_count,
            &options.source_file,
        )
    }
    .map_err(|message| {
        BuildError::Diagnostics(vec![Diagnostic::error("E4008", message, program.span)])
    })?;
    build_assembly(&assembly, output, emit_asm, options)
}

// ---------------------------------------------------------------------------
// Toolchain
// ---------------------------------------------------------------------------

fn build_assembly(
    assembly: &str,
    output: &Path,
    emit_asm: bool,
    options: &CodegenOptions,
) -> Result<PathBuf, BuildError> {
    if emit_asm {
        let path = output.with_extension("s");
        fs::write(&path, assembly).map_err(|err| {
            BuildError::Message(format!("cannot write {}: {err}", path.display()))
        })?;
    }

    let Some(archive) = &options.runtime_archive else {
        return Err(BuildError::Message(
            "E4020: executable builds require the self-hosted runtime archive (`libtessrt.a` / `tessrt.lib`); \
             the `as`/`cc` and `runtime.c` fallback was removed in v0.5 M24"
                .to_string(),
        ));
    };
    self_hosted_link(assembly, output, archive, options)
}

/// Self-hosted link path (v0.5 M22D).
///
/// Encodes the emitted AT&T assembly with [`crate::asm`], writes an ELF64
/// object, and links it with [`crate::link`] against the Tess runtime archive
/// plus the Linux `_start` shim. No external assembler or C compiler is run.
fn self_hosted_link(
    assembly: &str,
    output: &Path,
    archive: &Path,
    options: &CodegenOptions,
) -> Result<PathBuf, BuildError> {
    if !options.link_args.is_empty() {
        return Err(BuildError::Message(
            "E4020: `--link-arg` is not supported by the self-hosted linker yet (M22 follow-up work)"
                .to_string(),
        ));
    }
    let target = options.resolved_target().map_err(BuildError::Message)?;
    let (mut object, debug_info) =
        crate::asm::assemble_with_debug(assembly, target.object_format)
            .map_err(|message| BuildError::Message(format!("tess-asm: error: {message}")))?;
    if options.debug {
        crate::debug::attach(&mut object, &debug_info)
            .map_err(|message| BuildError::Message(format!("tess-debug: error: {message}")))?;
    }
    let bytes = object
        .write()
        .map_err(|message| BuildError::Message(format!("tess-obj: error: {message}")))?;

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temp_dir = std::env::temp_dir().join(format!("tess-link-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&temp_dir).map_err(|err| {
        BuildError::Message(format!("cannot create {}: {err}", temp_dir.display()))
    })?;
    let object_path = temp_dir.join("program.o");
    fs::write(&object_path, bytes).map_err(|err| {
        BuildError::Message(format!("cannot write {}: {err}", object_path.display()))
    })?;

    let output_abs = if output.is_absolute() {
        output.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|dir| dir.join(output))
            .unwrap_or_else(|_| output.to_path_buf())
    };
    let target = options
        .resolved_target()
        .map_err(BuildError::Message)?
        .triple
        .to_string();
    let mut inputs = vec![object_path];
    inputs.extend(options.link_objects.iter().cloned());
    inputs.push(archive.to_path_buf());
    let link_options = crate::link::LinkOptions {
        inputs,
        output: output_abs.clone(),
        target,
        entry: None,
        print_map: false,
        shared: false,
        exports: Vec::new(),
    
        allow_imports: options
            .extern_imports
            .iter()
            .map(|import| match &import.library {
                Some(library) => {
                    crate::link::ImportAllow::from_library(&import.symbol, library)
                }
                None => crate::link::ImportAllow::system(&import.symbol),
            })
            .collect(),
    };
    let result = crate::link::link(&link_options)
        .map_err(|message| BuildError::Message(format!("tess-link: error: {message}")));
    let _ = fs::remove_dir_all(&temp_dir);
    result?;
    Ok(output_abs)
}

