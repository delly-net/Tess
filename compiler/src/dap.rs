//! `tessrc dap` — Debug Adapter Protocol entry point (M4).
//!
//! Tess does not embed a debugger. Instead this command builds the program and
//! proxies the DAP byte stream to an optional external LLDB adapter
//! (`lldb-dap`). When a Tess source file is given, `launch`
//! requests are rewritten to point at the freshly built binary; without a
//! source file the proxy is transparent and the client supplies `program`.

use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::check;
use crate::codegen::{self, CodegenOptions};
use crate::diagnostic::Severity;
use crate::module::{self, StdlibRoots};

#[derive(Debug, Default, Clone)]
pub struct DapOptions {
    /// Tess source file to build and debug. `None` runs as a pure proxy.
    pub source: Option<PathBuf>,
    /// Program arguments injected into `launch` requests.
    pub program_args: Vec<String>,
    /// v0.4 standard library roots used to resolve `std::<name>` imports.
    pub stdlib_roots: StdlibRoots,
}

/// Run the DAP adapter. Returns the adapter's exit code.
pub fn run(options: &DapOptions) -> Result<u8, String> {
    let lldb_dap = find_lldb_dap().ok_or_else(|| {
        "lldb-dap not found; install an LLDB adapter or set TESS_LLDB_DAP".to_string()
    })?;

    let mut temp_dir: Option<PathBuf> = None;
    let mut launch = None;
    if let Some(source) = &options.source {
        let (program, source_file) = match build_debug_binary(source, &options.stdlib_roots) {
            Ok(value) => value,
            Err(DapBuildError::Compile) => return Ok(1),
            Err(DapBuildError::Tool(message)) => return Err(message),
        };
        launch = Some(LaunchTarget {
            program,
            args: options.program_args.clone(),
        });
        temp_dir = Some(source_file);
    }

    let result = proxy(&lldb_dap, launch.as_ref());

    if let Some(dir) = temp_dir {
        let _ = fs::remove_dir_all(dir);
    }

    result
}

struct LaunchTarget {
    program: PathBuf,
    args: Vec<String>,
}

enum DapBuildError {
    /// The program has compile errors (diagnostics already printed).
    Compile,
    /// Toolchain or IO failure.
    Tool(String),
}

fn build_debug_binary(
    source: &Path,
    roots: &StdlibRoots,
) -> Result<(PathBuf, PathBuf), DapBuildError> {
    let loaded = module::load_graph(source, roots).map_err(DapBuildError::Tool)?;
    let mut diagnostics = loaded.diagnostics.clone();
    let mut table = crate::check::TypeTable::default();
    if !diagnostics
        .iter()
        .any(|entry| matches!(entry.diagnostic.severity, Severity::Error))
    {
        let (semantic, typed) = check::check_program_typed(&loaded.graph.lowered);
        table = typed;
        diagnostics.extend(
            semantic
                .into_iter()
                .map(|diagnostic| loaded.graph.map_lowered_diagnostic(diagnostic)),
        );
    }
    if diagnostics
        .iter()
        .any(|entry| matches!(entry.diagnostic.severity, Severity::Error))
    {
        for unit in &loaded.graph.units {
            for entry in diagnostics.iter().filter(|entry| entry.unit == unit.id) {
                if matches!(entry.diagnostic.severity, Severity::Error) {
                    eprint!(
                        "{}",
                        entry.diagnostic.render_human(&unit.display, &unit.source)
                    );
                }
            }
        }
        return Err(DapBuildError::Compile);
    }

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temp_dir = env::temp_dir().join(format!("tess-dap-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&temp_dir).map_err(|err| {
        DapBuildError::Tool(format!("cannot create {}: {err}", temp_dir.display()))
    })?;
    let executable = temp_dir.join(if cfg!(windows) {
        "program.exe"
    } else {
        "program"
    });

    // v0.5 M22E/M22T: on the supported Linux and Windows x86-64 hosts the
    // debug build uses the self-hosted assembler/linker and emits DWARF, so
    // `tessrc dap` no longer needs GNU `as` or a C compiler. Other hosts keep
    // the transitional path.
    let runtime_archive = if cfg!(all(
        target_arch = "x86_64",
        any(target_os = "linux", target_os = "windows")
    )) {
        Some(crate::cli::host_runtime_archive().map_err(DapBuildError::Tool)?)
    } else {
        None
    };
    let codegen_options = CodegenOptions {
        debug: true,
        json_errors: false,
        source_file: source.to_string_lossy().to_string(),
        module_ids: loaded.graph.module_ids.clone(),
        runtime_archive,
        ..CodegenOptions::default()
    };
    codegen::build_executable_typed_with(
        &loaded.graph.lowered,
        &table,
        source,
        &executable,
        false,
        &codegen_options,
    )
    .map_err(|error| match error {
        codegen::BuildError::Diagnostics(diagnostics) => {
            let mapped: Vec<_> = diagnostics
                .into_iter()
                .map(|diagnostic| loaded.graph.map_lowered_diagnostic(diagnostic))
                .collect();
            for unit in &loaded.graph.units {
                for entry in mapped.iter().filter(|entry| entry.unit == unit.id) {
                    eprint!(
                        "{}",
                        entry.diagnostic.render_human(&unit.display, &unit.source)
                    );
                }
            }
            DapBuildError::Compile
        }
        codegen::BuildError::Message(message) => DapBuildError::Tool(message),
    })?;

    let absolute = if executable.is_absolute() {
        executable
    } else {
        env::current_dir()
            .map(|dir| dir.join(&executable))
            .unwrap_or(executable)
    };
    Ok((absolute, temp_dir))
}

/// Locate an optional external `lldb-dap` adapter.
pub fn find_lldb_dap() -> Option<PathBuf> {
    if let Some(path) = env::var_os("TESS_LLDB_DAP") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let names: &[&str] = if cfg!(windows) {
        &["lldb-dap.exe", "lldb-dap"]
    } else {
        &["lldb-dap", "lldb-dap.exe"]
    };
    for name in names {
        if let Some(paths) = env::var_os("PATH") {
            for dir in env::split_paths(&paths) {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn proxy(lldb_dap: &Path, launch: Option<&LaunchTarget>) -> Result<u8, String> {
    let mut child = Command::new(lldb_dap)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("cannot start {}: {err}", lldb_dap.display()))?;

    let mut child_stdin = child.stdin.take().expect("child stdin");
    let child_stdout = child.stdout.take().expect("child stdout");
    let child_stderr = child.stderr.take().expect("child stderr");

    let stdout_thread = thread::spawn(move || copy_stream(child_stdout, io::stdout()));
    let stderr_thread = thread::spawn(move || copy_stream(child_stderr, io::stderr()));

    let launch = launch.cloned();
    // The pump thread owns stdin. It is detached: if the adapter exits first,
    // waiting on the child must not block on a client that is still attached.
    let _pump = thread::spawn(move || pump_client(&mut child_stdin, launch.as_ref()));

    let status = child
        .wait()
        .map_err(|err| format!("lldb-dap failed: {err}"))?;
    let _ = stdout_thread.join();
    let _ = stderr_thread.join();

    Ok(status
        .code()
        .map(|code| code.clamp(0, 255) as u8)
        .unwrap_or(1))
}

impl Clone for LaunchTarget {
    fn clone(&self) -> Self {
        Self {
            program: self.program.clone(),
            args: self.args.clone(),
        }
    }
}

fn copy_stream<R: Read, W: Write>(mut from: R, mut to: W) {
    let mut buffer = [0u8; 8192];
    loop {
        match from.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(count) => {
                if to.write_all(&buffer[..count]).is_err() {
                    break;
                }
                let _ = to.flush();
            }
        }
    }
}

fn pump_client<W: Write>(out: &mut W, launch: Option<&LaunchTarget>) {
    let stdin = io::stdin();
    let mut input = stdin.lock();
    while let Ok(Some(mut body)) = read_message(&mut input) {
        if let Some(target) = launch {
            body = rewrite_launch(&body, target);
        }
        if write_message(out, &body).is_err() {
            break;
        }
    }
}

/// Read one DAP `Content-Length` framed message body.
fn read_message<R: Read>(input: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut header = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match input.read(&mut byte)? {
            0 => return Ok(None),
            _ => header.push(byte[0]),
        }
        if header.ends_with(b"\r\n\r\n") || header.ends_with(b"\n\n") {
            break;
        }
        if header.len() > 8192 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "DAP header too large",
            ));
        }
    }
    let text = String::from_utf8_lossy(&header);
    let mut length = None;
    for line in text.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse::<usize>().ok();
        }
    }
    let Some(length) = length else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "missing Content-Length",
        ));
    };
    let mut body = vec![0u8; length];
    input.read_exact(&mut body)?;
    Ok(Some(body))
}

fn write_message<W: Write>(out: &mut W, body: &[u8]) -> io::Result<()> {
    write!(out, "Content-Length: {}\r\n\r\n", body.len())?;
    out.write_all(body)?;
    out.flush()
}

/// Rewrite a `launch` request so the adapter debugs the built Tess binary.
///
/// The injected `program`/`args` fields belong inside the request's
/// `arguments` object; inserting them into the top-level request object is
/// ignored by `lldb-dap` (launch fails with "`program` ... should be
/// provided").
fn rewrite_launch(body: &[u8], target: &LaunchTarget) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(body) else {
        return body.to_vec();
    };
    if !request_is_launch(text) {
        return body.to_vec();
    }
    match arguments_object_open(text) {
        Some(open) => {
            let Some(close) = matching_brace(text, open) else {
                return body.to_vec();
            };
            let existing = &text[open..close];
            let fields = launch_fields(existing, target);
            if fields.is_empty() {
                return body.to_vec();
            }
            let inner = &text[open + 1..close];
            let injection = if inner.trim().is_empty() {
                fields
            } else {
                format!("{fields},")
            };
            let mut out = String::with_capacity(body.len() + injection.len());
            out.push_str(&text[..=open]);
            out.push_str(&injection);
            out.push_str(&text[open + 1..]);
            out.into_bytes()
        }
        None => {
            // No `arguments` object: add one carrying the injected fields.
            let Some(close) = text.rfind('}') else {
                return body.to_vec();
            };
            let fields = launch_fields("", target);
            if fields.is_empty() {
                return body.to_vec();
            }
            let before = text[..close].trim_end();
            let separator = if before.ends_with('{') { "" } else { "," };
            let mut out = String::with_capacity(text.len() + fields.len() + 20);
            out.push_str(before);
            out.push_str(separator);
            out.push_str("\"arguments\":{");
            out.push_str(&fields);
            out.push('}');
            out.push_str(&text[close..]);
            out.into_bytes()
        }
    }
}

/// JSON fields to inject for missing `program`/`args` entries.
fn launch_fields(existing: &str, target: &LaunchTarget) -> String {
    let mut fields: Vec<String> = Vec::new();
    if !existing.contains("\"program\"") {
        fields.push(format!(
            "\"program\":{}",
            json_string(&target.program.to_string_lossy())
        ));
    }
    if !target.args.is_empty() && !existing.contains("\"args\"") {
        let items: Vec<String> = target.args.iter().map(|arg| json_string(arg)).collect();
        fields.push(format!("\"args\":[{}]", items.join(",")));
    }
    fields.join(",")
}

/// Offset of the `{` opening the top-level `arguments` object, if any.
fn arguments_object_open(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let key = b"\"arguments\"";
    let mut depth = 0usize;
    let mut index = 0usize;
    let mut in_string = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if in_string {
            if byte == b'\\' {
                index += 2;
                continue;
            }
            if byte == b'"' {
                in_string = false;
            }
            index += 1;
            continue;
        }
        match byte {
            b'"' => {
                if depth == 1 && bytes[index..].starts_with(key) {
                    let mut cursor = index + key.len();
                    while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                        cursor += 1;
                    }
                    if cursor < bytes.len() && bytes[cursor] == b':' {
                        cursor += 1;
                        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                            cursor += 1;
                        }
                        if cursor < bytes.len() && bytes[cursor] == b'{' {
                            return Some(cursor);
                        }
                    }
                }
                in_string = true;
            }
            b'{' => depth += 1,
            b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        index += 1;
    }
    None
}

/// Offset of the `}` matching the `{` at `open`, skipping string literals.
fn matching_brace(text: &str, open: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut index = open;
    let mut in_string = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if in_string {
            if byte == b'\\' {
                index += 2;
                continue;
            }
            if byte == b'"' {
                in_string = false;
            }
        } else {
            match byte {
                b'"' => in_string = true,
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(index);
                    }
                }
                _ => {}
            }
        }
        index += 1;
    }
    None
}

fn request_is_launch(text: &str) -> bool {
    let Some(command) = text.find("\"command\"") else {
        return false;
    };
    let rest = &text[command + "\"command\"".len()..];
    let Some(colon) = rest.find(':') else {
        return false;
    };
    let value = rest[colon + 1..].trim_start();
    value.starts_with("\"launch\"")
}

fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_launch_without_program() {
        let target = LaunchTarget {
            program: PathBuf::from("C:/tmp/program.exe"),
            args: vec!["--flag".to_string(), "a b".to_string()],
        };
        let body = br#"{"seq":1,"type":"request","command":"launch","arguments":{"cwd":"."}}"#;
        let text = String::from_utf8(rewrite_launch(body, &target)).unwrap();
        assert_eq!(
            text,
            r#"{"seq":1,"type":"request","command":"launch","arguments":{"program":"C:/tmp/program.exe","args":["--flag","a b"],"cwd":"."}}"#
        );
    }

    #[test]
    fn rewrites_launch_with_empty_arguments() {
        let target = LaunchTarget {
            program: PathBuf::from("C:/tmp/program.exe"),
            args: vec!["--flag".to_string()],
        };
        let body = br#"{"seq":1,"type":"request","command":"launch","arguments":{}}"#;
        let text = String::from_utf8(rewrite_launch(body, &target)).unwrap();
        assert_eq!(
            text,
            r#"{"seq":1,"type":"request","command":"launch","arguments":{"program":"C:/tmp/program.exe","args":["--flag"]}}"#
        );
    }

    #[test]
    fn rewrites_launch_without_arguments_object() {
        let target = LaunchTarget {
            program: PathBuf::from("C:/tmp/program.exe"),
            args: vec![],
        };
        let body = br#"{"seq":1,"type":"request","command":"launch"}"#;
        let text = String::from_utf8(rewrite_launch(body, &target)).unwrap();
        assert_eq!(
            text,
            r#"{"seq":1,"type":"request","command":"launch","arguments":{"program":"C:/tmp/program.exe"}}"#
        );
    }

    #[test]
    fn leaves_non_launch_requests_untouched() {
        let target = LaunchTarget {
            program: PathBuf::from("p"),
            args: vec![],
        };
        let body = br#"{"command":"initialize"}"#;
        assert_eq!(rewrite_launch(body, &target), body.to_vec());
    }

    #[test]
    fn keeps_existing_program() {
        let target = LaunchTarget {
            program: PathBuf::from("p"),
            args: vec![],
        };
        let body = br#"{"command":"launch","arguments":{"program":"other"}}"#;
        assert_eq!(rewrite_launch(body, &target), body.to_vec());
    }
}
