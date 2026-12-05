//! Code generation for the v0.5 MIR backend (M19).
//!
//! The pipeline is:
//!
//! ```text
//! typed AST -> MIR (lower) -> x86-64 assembly -> self-hosted assembler/`tess-link`
//! ```
//!
//! No LLVM component is used: the assembly emitter lives in [`crate::backend`].
//! The default Linux x86-64 path encodes with [`crate::asm`] and links with
//! [`crate::link`] against `libtessrt.a`; the transitional `as`+`cc` path only
//! remains for API callers that opt out of `runtime_archive`.
//!
//! `--emit-obj` (M20) bypasses the external assembler: [`crate::asm`] encodes
//! the emitted assembly directly and [`crate::obj`] writes an ELF64 or COFF x64
//! object.
//!
//! Scope of this first backend cut is documented in
//! `design/plan/v0.5升级计划.md` and the project README: core language
//! constructs that the M18 MIR lowering supports can be built and run;
//! `tess test` lowers test blocks to `tess_test_<n>` and emits a dispatch
//! wrapper (M22C). Since M22G cdylib builds are produced by [`crate::cdylib`]
//! with the self-hosted assembler and `tess-link --shared`; M22H generates the
//! plugin bridge in [`crate::bridge`]. Windows targets still fail with
//! explicit errors instead of falling back to any other backend.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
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
    /// When `Some`, [`build_executable_typed_with`] and
    /// [`build_test_executable_with`] assemble the program with the
    /// self-hosted encoder and link it with [`crate::link`] against this
    /// archive plus the Linux entry shim, without invoking `as`, `cc` or
    /// compiling `runtime.c`. When `None`, the transitional `as`+`cc` path is
    /// used (API callers that need the old path, e.g. DAP debug builds).
    pub runtime_archive: Option<PathBuf>,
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
/// Mirrors [`generate_assembly`] for the `tess test` entry point: test blocks
/// become `tess_test_<index>` and the wrapper selects one through `argv[1]`.
pub fn generate_test_runner_with(
    program: &Program,
    _module_name: &str,
    table: &TypeTable,
    options: &CodegenOptions,
) -> Result<String, Vec<Diagnostic>> {
    let module = lower::lower_test_program(program, table, &crate::plugin::target_triple())?;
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
    backend::x86_64::emit_test_program(&module, options.json_errors, test_count)
        .map_err(|message| vec![Diagnostic::error("E4008", message, program.span)])
}

/// Generate x86-64 assembly for a typed program.
pub fn generate_assembly(
    program: &Program,
    table: &TypeTable,
    options: &CodegenOptions,
) -> Result<String, Vec<Diagnostic>> {
    let target = crate::plugin::target_triple();
    if target.contains("windows") && options.debug {
        return Err(vec![Diagnostic::error(
            "E4020",
            "debug information (DWARF/PDB) is not supported on Windows x64 yet (v0.5 M22M boundary)",
            program.span,
        )]);
    }
    if target.contains("windows") && options.plugin.is_some() {
        return Err(vec![Diagnostic::error(
            "E4020",
            "plugin bridge builds are not supported on Windows x64 yet (v0.5 M22M boundary)",
            program.span,
        )]);
    }
    if options.plugin.is_some() && options.debug {
        return Err(vec![Diagnostic::error(
            "E4020",
            "debug information is not supported for plugin bridge builds yet (M22H)",
            program.span,
        )]);
    }
    let mut module = if options.debug {
        lower::lower_program_debug(program, table, &target)?
    } else if options.plugin.is_some() {
        let externs: std::collections::HashSet<String> =
            options.extern_symbols.keys().cloned().collect();
        lower::lower_program_with_externs(
            program,
            table,
            &target,
            &externs,
            &options.extern_symbols,
        )?
    } else {
        lower::lower_program(program, table, &target)?
    };
    let mut extra = String::new();
    if let Some(plugin) = &options.plugin {
        extra =
            crate::bridge::append(&mut module, plugin, program.span).map_err(
                |error| match error {
                    BuildError::Diagnostics(diagnostics) => diagnostics,
                    BuildError::Message(message) => {
                        vec![Diagnostic::error("E4008", message, program.span)]
                    }
                },
            )?;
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
            &crate::debug::display_file(&options.source_file),
        )
    } else {
        backend::x86_64::emit_program(&module, options.json_errors)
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
    let assembly = generate_assembly(program, table, options).map_err(BuildError::Diagnostics)?;
    let (mut object, debug_info) =
        crate::asm::assemble_with_debug(&assembly, crate::obj::ObjectFormat::host())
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
            "E4008: cdylib builds are not supported here; use `tessc build --lib` (M22G)"
                .to_string(),
        ));
    }
    if options.plugin.is_some() && options.runtime_archive.is_none() {
        return Err(BuildError::Message(
            "E4020: plugin host builds require the self-hosted runtime archive (`libtessrt.a`); \
             the `as`/`cc` fallback is no longer supported (M22H)"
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
        "LLVM IR generation was removed in v0.5; cdylibs are built with `tessc build --lib` (M22G)",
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

/// Build a `tess test` executable with default options.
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

/// Build a `tess test` executable (v0.5 M22C).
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
    if crate::plugin::target_triple().contains("windows") && options.debug {
        return Err(BuildError::Message(
            "E4020: debug information (DWARF/PDB) is not supported on Windows x64 yet (v0.5 M22M boundary)"
                .to_string(),
        ));
    }
    let test_count = program
        .decls
        .iter()
        .filter(|decl| matches!(decl, crate::ast::Decl::Test(_)))
        .count();
    let target = crate::plugin::target_triple();
    let module = if options.debug {
        lower::lower_test_program_debug(program, table, &target)
    } else {
        lower::lower_test_program(program, table, &target)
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
            &crate::debug::display_file(&options.source_file),
        )
    } else {
        backend::x86_64::emit_test_program(&module, options.json_errors, test_count)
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

    if let Some(archive) = &options.runtime_archive {
        return self_hosted_link(assembly, output, archive, options);
    }

    let assembler = find_tool("as", "TESS_AS").ok_or_else(|| {
        BuildError::Message(
            "assembler `as` not found; install GNU binutils or set TESS_AS".to_string(),
        )
    })?;
    let compiler = find_cc().ok_or_else(|| {
        BuildError::Message(
            "C compiler `cc` not found; install a system C compiler or set TESS_CC".to_string(),
        )
    })?;

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temp_dir = std::env::temp_dir().join(format!("tess-mir-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&temp_dir).map_err(|err| {
        BuildError::Message(format!("cannot create {}: {err}", temp_dir.display()))
    })?;
    let asm_path = temp_dir.join("program.s");
    let obj_path = temp_dir.join("program.o");
    let runtime_path = temp_dir.join("runtime.c");
    let runtime_obj = temp_dir.join("runtime.o");
    fs::write(&asm_path, assembly).map_err(|err| {
        BuildError::Message(format!("cannot write {}: {err}", asm_path.display()))
    })?;
    fs::write(&runtime_path, include_str!("runtime.c")).map_err(|err| {
        BuildError::Message(format!("cannot write {}: {err}", runtime_path.display()))
    })?;

    let output_abs = if output.is_absolute() {
        output.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|dir| dir.join(output))
            .unwrap_or_else(|_| output.to_path_buf())
    };

    let result = (|| -> Result<(), BuildError> {
        run_tool(&assembler, ["--64", "-o"], &obj_path, &asm_path)?;
        let runtime_flags: &[&str] = if options.debug {
            &["-O0", "-g"]
        } else {
            &["-O2"]
        };
        let mut runtime_command = Command::new(&compiler);
        runtime_command.arg("-c");
        for flag in runtime_flags {
            runtime_command.arg(flag);
        }
        runtime_command
            .arg(&runtime_path)
            .arg("-o")
            .arg(&runtime_obj);
        run_command(runtime_command, "runtime compilation")?;

        let mut link = Command::new(&compiler);
        link.arg("-no-pie").arg("-o").arg(&output_abs);
        link.arg(&obj_path).arg(&runtime_obj);
        for arg in &options.link_args {
            link.arg(arg);
        }
        run_command(link, "link")?;
        Ok(())
    })();

    match result {
        Ok(()) => {
            let _ = fs::remove_dir_all(&temp_dir);
            Ok(output_abs)
        }
        Err(error) => Err(error),
    }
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
    let (mut object, debug_info) =
        crate::asm::assemble_with_debug(assembly, crate::obj::ObjectFormat::host())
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
    let target = crate::plugin::target_triple().to_string();
    let link_options = crate::link::LinkOptions {
        inputs: vec![object_path, archive.to_path_buf()],
        output: output_abs.clone(),
        target,
        entry: None,
        print_map: false,
        shared: false,
        exports: Vec::new(),
    };
    let result = crate::link::link(&link_options)
        .map_err(|message| BuildError::Message(format!("tess-link: error: {message}")));
    let _ = fs::remove_dir_all(&temp_dir);
    result?;
    Ok(output_abs)
}

fn run_tool<const N: usize>(
    tool: &Path,
    leading: [&str; N],
    output: &Path,
    input: &Path,
) -> Result<(), BuildError> {
    let mut command = Command::new(tool);
    for arg in leading {
        command.arg(arg);
    }
    command.arg(output).arg(input);
    run_command(command, "assembly")
}

fn run_command(mut command: Command, stage: &str) -> Result<(), BuildError> {
    let rendered = format!("{command:?}");
    let output = command.output().map_err(|err| {
        BuildError::Message(format!("failed to run {stage} command {rendered}: {err}"))
    })?;
    if output.status.success() {
        return Ok(());
    }
    Err(BuildError::Message(format!(
        "{stage} failed ({}):\n{}{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )))
}

/// Locate `cc` (or `gcc`) for runtime compilation and linking.
pub fn find_cc() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("TESS_CC") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    find_tool("cc", "TESS_CC").or_else(|| find_tool("gcc", "TESS_CC"))
}

/// LLVM/clang is no longer part of the toolchain. This compatibility shim
/// exists so the legacy test guards (written for the LLVM backend) compile;
/// it always reports that clang is unavailable.
#[deprecated(note = "LLVM/clang support was removed in v0.5; use find_cc()")]
pub fn find_clang() -> Option<PathBuf> {
    None
}

fn find_tool(name: &str, env_var: &str) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(env_var) {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let path = std::env::var_os("PATH")?;
    let suffix = std::env::consts::EXE_SUFFIX;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(format!("{name}{suffix}"));
        if candidate.is_file() {
            return Some(candidate);
        }
        // Some systems only install versioned assemblers (avoid guessing for
        // `cc`, where `cc` is virtually always present).
        if name == "as" {
            let candidate = dir.join(format!("as{suffix}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}
