<div align="center">

<img src="design/icon/tess.png" width="120" alt="Tess logo">

# Tess

**An AI-first CLI programming language with zero-ambiguity syntax, fully static inference, AOT native execution, and structured diagnostics.**

[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Rust 2021](https://img.shields.io/badge/rust-2021-orange?logo=rust&logoColor=white)](compiler/)
[![Backend](https://img.shields.io/badge/backend-MIR%20x86--64-blueviolet)](compiler/)
[![Milestone: M8 self-hosting](https://img.shields.io/badge/milestone-M8%20self--hosting-brightgreen)](compiler-tess/)
[![GitHub stars](https://img.shields.io/github/stars/delly-net/Tess?logo=github)](https://github.com/delly-net/Tess/stargazers)

**English** · [简体中文](README.zh-CN.md)

</div>

---

Tess is a statically typed, ahead-of-time compiled language designed to be written, read, and repaired by AI agents as reliably as by humans. Its grammar is deliberately explicit and locally decidable: braces instead of indentation semantics, mandatory semicolons, parenthesized conditions, no macros, no overloading, no implicit conversions, no inheritance, no truthiness, no `null`, no exceptions, and no implicit returns. Every expression is fully type-inferred at compile time; anything that cannot be decided is a compile error, never a silent fallback to a dynamic type.

This repository contains a Rust reference compiler (`tessc`) and a self-hosted compiler written in Tess itself.

## Table of Contents

- [Features](#features)
- [AI-Friendly by Design](#ai-friendly-by-design)
- [Quick Start](#quick-start)
- [Dynamic Libraries and Source Plugins](#dynamic-libraries-and-source-plugins)
- [CLI at a Glance](#cli-at-a-glance)
- [Project Structure](#project-structure)
- [Language at a Glance](#language-at-a-glance)
- [Capabilities Overview](#capabilities-overview)
- [Milestones & Roadmap](#milestones--roadmap)
- [Bootstrap Compiler](#bootstrap-compiler)
- [Diagnostics](#diagnostics)
- [Documentation](#documentation)
- [Known Limitations](#known-limitations)
- [Contributing](#contributing)
- [License](#license)

## Features

- **Zero-ambiguity, AI-first grammar.** Every rule is local and mechanically decidable — explicit `{}` blocks, `;` termination, parenthesized conditions, and no automatic semicolon insertion.
- **Fully static type system.** Function bodies are entirely inferred, signatures and fields are explicit, generics are monomorphized, and `Option`/`Result` with `?` make every failure path visible.
- **AOT native code generation.** The compiler lowers through a target-independent MIR to self-hosted x86-64 assembly, encodes it with a self-hosted assembler, and links it with the self-hosted `tess-link` against the Tess runtime; no LLVM, `clang`, `as`, `cc`, interpreter, or runtime JIT.
- **Predictable memory management.** `String` uses automatic reference counting with value semantics; dynamic arrays use reference-counted buffers with copy-on-write. ARC insertion in the MIR backend is not implemented yet, so long-running programs may retain strings and array buffers.
- **Structured diagnostics.** Stable error-code ranges, 1-based line/column spans, deterministic ordering, and both human-readable and JSON Lines output for tooling.
- **A complete CLI toolchain.** `check`, `build`, `run`, `test`, `fmt`, `doc`, and `dap` ship in one binary.
- **Self-hosting.** `compiler-tess/` reimplements the compiler in Tess; it builds native executables and checks its own source with zero diagnostics.

## AI-Friendly by Design

Tess is written *for* AI-generated programs, and the repository is built so AI agents can safely **verify, repair, and extend** the language and its toolchain:

- **Local, mechanically decidable grammar.** Braces instead of indentation, mandatory semicolons, parenthesized conditions, and no automatic semicolon insertion. There are no macros, overloading, implicit conversions, inheritance, truthiness, `null`, or exceptions — a single token sequence has exactly one legal parse.
- **No silent fallback.** Function bodies are fully inferred at compile time; anything that cannot be decided is a compile error. There is no dynamic escape hatch that would let a plausible-looking program "work" at runtime with different semantics.
- **Machine-repairable diagnostics.** Stable `E1xxx`–`E6xxx`/`R1xxx` codes, 1-based line/column spans, deterministic ordering, and JSON Lines output (`code`, `severity`, `message`, `span`, `notes`, `fixes`) turn every error into a structured, testable repair task.
- **A verifiable feedback loop.** `tess check --diagnostics=json`, `tess test --format=json`, and `tess fmt --check` give an agent a closed loop — edit → check → test → format — with machine-readable results and conventional exit codes.
- **Two implementations as ground truth.** [`compiler-tess/`](compiler-tess/README.md) implements the compiler in Tess and is required to match the Rust reference compiler on **error code + line/column span**, so an agent can read both and cross-check behavior.
- **One source of truth for semantics.** Grammar, type system, memory model, diagnostics, and the standard library live in the [language specification](design/grammar/Tess基础语法规范.md); public behavior changes must update the spec and both READMEs.

> **To AI agents reading this repository:** you are welcome to contribute. See [For AI Agents and AI-Assisted Contributors](#for-ai-agents-and-ai-assisted-contributors) for a verifiable workflow and ground rules.

## Quick Start

### Prerequisites

- **Rust** toolchain (edition 2021).
- **`lldb-dap`** (optional) for `tess dap`.

The default build path uses the self-hosted x86-64 assembler, the self-hosted `tess-link` linker, and the prebuilt Tess runtime archive; it does not require LLVM, `clang`, GNU `as`, or a system C compiler.

Relevant environment variables:

| Variable | Purpose |
| --- | --- |
| `TESS_LLDB_DAP` | Explicit path to `lldb-dap` for the DAP server. |
| `TESS_LINK` | Explicit path to the self-hosted `tess-link` linker used by the bootstrap compiler. |
| `TESS_RUNTIME_ARCHIVE` | Override the Tess runtime archive (`libtessrt.a`/`tessrt.lib`) used when linking. |

### Build and Test

```bash
git clone https://github.com/delly-net/Tess.git
cd Tess/compiler

cargo build
cargo test

# Check a directory of programs (lexing + parsing + semantic analysis)
cargo run -- check tests/fixtures/types/ok

# Run an end-to-end example
cargo run -- run tests/fixtures/run/m3/struct_impl.tess

# Run test blocks (TAP by default, JSON Lines with --format=json)
cargo run -- test tests/fixtures/test/ok.tess
```

### Hello, Tess!

The repository includes a ready-to-build sample at [`demo/hello/hello.tess`](demo/hello/hello.tess):

```tess
fn main() -> Unit {
    print("Hello, Tess!");
    return;
}
```

```bash
cd compiler
cargo run -- run ../demo/hello/hello.tess
# Hello, Tess!
```

```bash
# Also write the generated x86-64 assembly and build a native executable
cargo run -- build --emit-asm -o hello ../demo/hello/hello.tess
```

`cargo run --bin tess -- ...` is equivalent to `cargo run -- ...` (`tess` is an alias of `tessc`).

### Build the Self-Hosted Compiler

Requires a built `compiler/target/debug/tessc`:

```bash
# From the repository root
compiler-tess/verify.sh
```

Windows PowerShell equivalents:

```powershell
# Embeds icon + VERSIONINFO by default; add -NoResources for a minimal build
powershell -NoProfile -ExecutionPolicy Bypass -File compiler-tess\build.ps1

# Build plus M5-M17 consistency, v0.4 parity, and C ABI artifact checks
powershell -NoProfile -ExecutionPolicy Bypass -File compiler-tess\verify.ps1
```

## CLI at a Glance

| Command | Description |
| --- | --- |
| `tess check <file\|dir>` | Lexical, syntax, and semantic checking. `--syntax-only` stops after parsing; `--diagnostics=json` emits JSON Lines. |
| `tess build <file>` | Compile to a native executable via MIR and the self-hosted x86-64 backend (Linux x86-64 links with `tessc link` and `libtessrt.a`; Windows x86-64 links with `tessc link` and `tessrt.lib` since M22M, and `tess link` also produces PE/COFF executables and DLLs). Supports `-o`, `--emit-mir`, `--emit-asm`, `--emit-obj`, `--no-link`, `--debug`, `--json-errors`, and `--link-arg`. |
| `tess check --lib [--manifest <path>]` | Validate a `tess.toml` export manifest and FFI-safe signatures without producing code. |
| `tess build --lib [--manifest <path>] [-o <dir>]` | Build a C ABI shared library (`.dll`/`.so`/`.dylib`) plus the generated `<name>.h` and `<name>.tessabi.json` contract. |
| `tess build --plugin-mode=dynamic\|static <file>` | Build a host that loads plugins at runtime (`dynamic`, exe + library) or bundles plugin sources into one executable (`static`). CLI overrides `[build] plugin-mode`; default is `dynamic`. |
| `tess abi verify <file.tessabi.json> [--library <path>]` | Validate schema/version/hash; with `--library`, statically read an ELF shared object's or Windows PE32+ DLL's export table and embedded ABI manifest (no C compiler, no execution). |
| `tess abi diff <a.json> <b.json>` | Report added, removed, or changed exports between two ABI manifests. |
| `tess res <script.rc> [-o <out.obj>]` | Compile the restricted `ICON`/`VERSIONINFO` resource script into a COFF `.rsrc` object for the PE link step (M22L; no `llvm-rc`). |
| `tess run <file> [-- args...]` | Build and run, forwarding arguments and the program exit code. |
| `tess test <file\|dir>` | Run `test` blocks in isolated subprocesses. TAP by default; `--format=json` emits JSON Lines. Root `test` blocks are lowered to indexed functions by the MIR backend (M22C). |
| `tess fmt <file\|dir>` | Token-level canonical formatting; `--check` reports files that would change. |
| `tess doc <file\|dir>` | Generate Markdown or HTML API docs from `///` comments (`--format=html`, `-o <dir>`). |
| `tess dap <file> [-- args...]` | Build with debug information and proxy `lldb-dap` with an injected `launch` configuration. |

Exit codes follow one convention: `0` success, `1` compilation error or failing tests, `2` invalid arguments, I/O, or toolchain errors. `run` forwards the program's own exit code.

## Project Structure

```text
Tess/
├── compiler/                    # Rust reference compiler (crate `tessc`, binary `tessc` / `tess`)
│   ├── src/                     # Lexer, parser, AST, semantic checks, MIR + x86-64 backend, DWARF (`debug.rs`), CLI
│   └── tests/                   # Fixtures and integration tests (M0–M12B, v0.4 M13–M17, v0.5 M18–M24)
├── compiler-tess/               # Self-hosted compiler written in Tess
│   ├── src/*.tess               # Prelude, lexer, parser, AST, semantics, codegen, toolchain
│   ├── build.sh                 # Build from the module-graph root with `tessc`
│   ├── build.ps1                # Windows PowerShell build; embeds icon/VERSIONINFO unless -NoResources
│   ├── verify.sh                # Build and run M5–M17 consistency, v0.4 parity, and C ABI checks
│   └── verify.ps1               # Windows PowerShell version of verify.sh
├── design/
│   ├── grammar/Tess基础语法规范.md   # Language specification
│   ├── plan/v0.2升级计划.md          # v0.2 upgrade plan
│   ├── plan/v0.3升级计划.md          # v0.3 dynamic-library upgrade plan
│   ├── plan/v0.4升级计划.md          # v0.4 file-import upgrade plan
│   └── icon/                     # Project logo (tess.svg source, tess.png export, tess.ico resource)
├── demo/
│   ├── hello/                   # Hello-world sample and generated artifacts
│   └── clib/                    # C ABI cdylib demo with Rust/Python/C# consumers
├── output/                      # Generated documentation
├── LICENSE                      # MIT
└── README.md
```

## Language at a Glance

```tess
struct P {
    pub var x: Int,
}

impl P {
    fn bump(self: &var Self) -> Unit {
        self.x += 1;
        return;
    }
}

fn main() -> Unit {
    var p = P { x: 1 };
    p.bump();
    print(format("{}", p.x));
    return;
}
```

Note the explicit `return;`, mandatory semicolons, explicit parameter types, and `&var Self` for in-place mutation. There is no hidden control flow and no implicit conversion — what you read is what the compiler checks.

## Dynamic Libraries and Source Plugins

A plugin is declared in the host manifest and imported like a normal module:

```toml
[package]
name = "host"
version = "0.3.0"

[build]
plugin-mode = "dynamic"            # CLI `--plugin-mode` overrides this

[plugins.math]
abi = "dist/math/math.tessabi.json"  # required in both modes
source = "plugins/math/src/math.tess" # required for static, optional for dynamic auto-build
path = "dist/math/{target}/math.{ext}" # dynamic only; omit when `source` builds the plugin
```

```tess
import plugin::math;

fn main() -> Result<Unit, Error> {
    let sum = math::add(1, 2)?;
    print(format("{}\n", sum));
    return ok(());
}
```

```text
tess build --plugin-mode=dynamic host.tess  # exe + plugin library
tess build --plugin-mode=static  host.tess  # single exe; plugin sources bundled
```

The compiler rebuilds the `plugin::<alias>` call surface from `.tessabi.json`, so calls stay type-safe without new syntax. `dynamic` loads lazily on first call and reports `R1101`/`R1102`/`R1103`/`R1104`; `static` links the plugin source into the host module graph and produces one executable. Never fall back silently: missing inputs fail with `E9007`/`E9008`.

### C ABI Demo: Tess from Rust, Python, and C#

[`demo/clib/`](demo/clib/) writes an `add` function in Tess, builds it as a cdylib with the bootstrap compiler, and loads the same library at runtime from Rust, Python, and C# consumers:

```bash
compiler-tess/build.sh            # Windows: compiler-tess\build.ps1
cd demo/clib
./build.sh                        # Windows: .\build.ps1 -> build/tess_clib/

python python/add_demo.py
cargo run --manifest-path rust/Cargo.toml
dotnet run --project csharp
```

The manifest exports `tess_clib_add` as `TessStatus tess_clib_add(int64_t a, int64_t b, int64_t *out_ret)`: `Int` maps to `int64_t` and the result is written through `out_ret`. All three consumers check the status code before reading the result; integer overflow (`INT64_MAX + 1`) surfaces as status `1` (panic) rather than two's-complement wraparound. The demo is verified on Windows; Unix scripts are provided but not yet verified in this repository — see [`demo/clib/README.md`](demo/clib/README.md) for details.

## Capabilities Overview

| Area | Supported today |
| --- | --- |
| **Core types** | `Int8/16/32/64`, `UInt8/16/32/64` (`Int` defaults to `Int64`), `Bool`, `Float32`/`Float64`, `Char`, `String`, tuples via structs/enums, `Option`, `Result`. |
| **Declarations** | Functions (including recursion), `let`/`var`, `const`, `type` aliases, `struct` + `impl`, `enum`, `trait` (static dispatch), generic functions/types with monomorphization, non-capturing lambdas, and `unsafe` blocks. |
| **Modules (v0.4)** | Relative-path file imports (`import "util.tess" as util;`), `pub` visibility, a static module graph, module-keyed type identity and symbols, and configurable standard library roots (`--stdlib-dir`, `TESS_STDLIB`, `tess stdlib`). Implemented in both the Rust reference compiler (`tessc`) and the bootstrap compiler (`compiler-tess`), with matching error codes and spans. |
| **Plugins (v0.3)** | `tess.toml` plugins, compiler-injected `plugin::<alias>` modules, lazy `LoadLibraryW`/`dlopen`, `R1101`–`R1105`, source plugins, and `--plugin-mode=dynamic|static`. Implemented in both `tessc` and `compiler-tess`. |
| **MIR + x86-64 backend (v0.5 M18–M24; M24 in progress)** | Target-independent MIR with an SSA verifier and deterministic `.mir` text, a self-hosted x86-64 System V assembly emitter used by the default `build`/`run` path, and a self-hosted assembler with ELF64/COFF x64 object writers. `--emit-mir`/`--emit-asm`/`--emit-obj`/`--no-link` are supported; `tess-objdump` reads the produced objects. ELF output is verified end-to-end on Linux with the self-hosted `tessc link` (M22D; earlier slices used `cc`); since M22J the self-hosted `tess-link` also links COFF x64 objects and archives into Windows PE32+ executables, and since M22M the Win64 ABI emitter plus the `runtime/platform/windows` shims and `runtime/prebuilt/x86_64-pc-windows-msvc/tessrt.lib` build and run minimal Tess programs (strings, arrays, structs/enums, floats, panic reports and `tess test`) on a Windows x86-64 host; since M22T Windows x86-64 `--debug` builds carry DWARF 4 (`.debug_abbrev`/`.debug_info`/`.debug_line`/`.debug_str`) directly in the PE image through long section names and a trailing COFF string table (no PDB; `.pdata`/`.xdata` remain the unwind data), while M22O makes `std::fs` (open/read/write/copy/remove/list), M22P makes `std::process` (run/spawn/pipe capture), and M22R makes the plugin runtime and bridge available on Windows x86-64. Since M22U, console stdout/stderr are detected with `GetConsoleMode` and written with `WriteConsoleW` after decoding UTF-8 to UTF-16, so non-ASCII output displays without `chcp 65001`; redirected pipes and files keep the original raw UTF-8 byte path. Since M22V, `--debug` builds record parameters and source-level locals as DWARF DIEs with `DW_OP_fbreg` frame locations (shared by ELF and PE), leaving internal lowering temporaries out. Since M22W, locals declared in nested lexical scopes carry `.debug_loc` location lists that bound their visibility to the scope (also shared by ELF and PE). Since M22D the default `build`/`run`/`test` path encodes with the self-hosted assembler and links with `tessc link` against `libtessrt.a`, without `as`, `cc` or `runtime.c`. M21A adds `unsafe` memory intrinsics (`ptr_from_int`/`load_u8`/`store_i64`/`memcpy`/…), width-aware loads/stores, a deterministic `ar` archive writer, and `tessc build-runtime`. M21B replaces the fixed 64 KiB arena with an mmap-backed first-fit allocator (block splitting, adjacent-block coalescing, dedicated large mappings released with `munmap`) and adds `runtime/core/string.tess` (ARC string core) plus `runtime/core/format.tess` (i64/bool/char), compiled per module into `libtessrt.a`; M21C adds `runtime/core/array.tess` (COW buffer core: allocate/reserve/release/clone/ensure-unique/slice/contains/sort plus the MIR array helpers) and `tess_f64_to_str`/`tess_f32_to_str` (`%g`-style fixed-precision formatting without `printf`; last-digit divergence for denormals is documented), archived as `array.o`; M21D adds `runtime/core/panic.tess` (human-readable and JSON Lines panic reports with frames and exit status 1), `runtime/core/io.tess` (raw `read`/`write` system calls), and `runtime/core/path.tess` (join/basename/dirname/extension), with `panic.o`/`io.o`/`path.o` in the archive; M21E adds `runtime/core/fs.tess` (read/write/copy/exists/is_dir/remove/list_dir plus `tess_last_error`, built on raw syscalls with `getdents64` replacing `ls`) and `runtime/core/cli.tess` (argv/envp/exit/test index, with `_start` now forwarding argc/argv to `main`), archived as `fs.o`/`cli.o`; M21F adds `runtime/core/process.tess` (`tess_process_run` captures stdout/stderr through `/bin/sh -c`; `tess_proc_spawn`/`read_chunk`/`write_str`/`close_stdin`/`wait`/`tess_stdio_poll`/`tess_stdin_read_chunk`/`tess_stdout_write_str` use raw `pipe`/`fork`/`dup2`/`execve`/`wait4`/`poll` instead of libc) and `--rebuild-runtime` for `build`/`run`/`test`, archived as `process.o`; M21G adds `runtime/core/ffi.tess` (JSON error records with runtime.c escaping, `tess_array_from_view`, ABI release helpers, and `tess_abi_result_ok`/`from_status` with a minimal JSON field scanner) plus `shim.s` 16-byte view functions (`tess_abi_last_error`/`string_view`/`array_view`) returned in `rax:rdx`, archived as `ffi.o`; M21H adds the FFI boundary guard (`runtime/platform/linux/ffi_guard.s`: `tess_ffi_jmp_buffer`/`tess_ffi_guard_arm`/`tess_ffi_guard_disarm` plus a lazily pulled `longjmp` thunk) and wires `panic.tess` to record `{"code":"R1xxx",...}` and longjmp back to the C wrapper, archived as `ffi_guard.o` (pure programs do not pull it and stay libc-free); M21I adds `runtime/core/plugin.tess` (path-cached handles, SHA-256 file verification, 1101/1102/1103/1105 error records, `tess_plugin_open`/`symbol`/`error_result`/`panic_result`) plus `runtime/platform/linux/plugin_os.s` (`dlopen`/`dlsym`/`dlerror` wrappers, dlsym function-pointer thunks, SHA-256 K table and 16-byte views), archived as `plugin.o`/`plugin_os.o` with `plugin_os.o` pulled only when plugin symbols are referenced; M22D later switched the default link path to the self-hosted linker. M22A adds a self-hosted Linux x86-64 ELF64 static linker (`tess-link` and `tessc link --entry/--print-map`) with global symbol resolution, on-demand `ar` member pulling, `Pc32`/`Plt32`/`Abs64`/`Abs32` relocations and `ET_EXEC` output, plus a `_start` shim in `libtessrt.a` (`tess_exit` lives in `cli.o` since M22D); `--emit-obj` + `build-runtime` + `link` produce a runnable executable without invoking `cc` or `ld` (Windows PE/COFF linking is delivered by M22J). M22B adds libc dynamic imports for the runtime's `dlopen`/`dlsym`/`dlerror`/`dlclose`/`longjmp`: a header `PT_LOAD` for `AT_PHDR`, `PT_INTERP`, `PT_DYNAMIC`, `DT_NEEDED=libc.so.6`, SysV `.hash`, `.dynsym`/`.dynstr`, `.rela.plt` (`R_X86_64_JUMP_SLOT`) and (since M22S) a lazy `PLT0` with per-import stubs are emitted only when such symbols are referenced; other undefined symbols still fail closed, pure programs stay static and libc-free, and `dlerror`, `dlopen("libc.so.6")` and runtime `plugin_os.o` loads link and run through `tessc link` with byte-identical output across runs. M22C restores `tess test` on the MIR backend: root `test` blocks lower to `tess_test_<index>`, the backend emits a `main` wrapper that selects `argv[1]` through `tess_test_index` and exits 2 for an unknown case. M22D switches the default `build`/`run`/`test` path to the self-hosted assembler plus `tessc link` and `libtessrt.a` (`CodegenOptions.runtime_archive`), auto-locating and incrementally rebuilding the runtime archive and linking without `as`/`cc`/`runtime.c`; the Tess runtime gains `print`/`eprint`/`eprintln` and `String::split`/`chars`, `--link-arg` reports `E4020` on the self-hosted path. M22E adds self-hosted DWARF 4 debug information: the MIR backend emits `.file`/`.loc`, the assembler resolves them, and `.debug_abbrev`/`.debug_info`/`.debug_line`/`.debug_str` plus a minimal `.eh_frame` (one `rbp`-frame FDE per function) are carried into the executable through `tessc link`; `build --debug` and `tess dap` use this path, so the debug build no longer needs `as` or a C compiler. M22F adds Linux shared objects through `tess-link --shared` / `tessc link --shared`: `ET_DYN` output with a header `PT_LOAD`, `PT_DYNAMIC`, SysV `.hash`, `.dynsym`/`.dynstr`, a minimal section table and `.rela.dyn` (`R_X86_64_RELATIVE`); only global symbols from command-line input objects (Tess `pub fn` and `main`) are exported, pulled archive members stay internal, libc imports use `DT_NEEDED=libc.so.6` with PLT/GOT, and pure shared objects carry no `PT_INTERP`/`DT_NEEDED`; a C `dlopen`/`dlsym` probe loads the object and calls `tess_fn_add(20,22)=42`. M22G adds self-hosted Linux cdylib code generation: `tessc build --lib` emits a C ABI wrapper per manifest export (libc `setjmp` panic boundary paired with the `ffi_guard.s` `longjmp` thunk, Bool/Char/string/slice validation and copying, `Result` unpacking, `TessStatus` 0/1/2/3), a MIR `tess_abi_version`, and an assembly `tess_abi_info` returning the 16-byte view in `rax:rdx`; internal Tess functions stay unexported, a controlled `LinkOptions.exports` list pulls the `tess_abi_*` runtime helpers, `setjmp` joins the libc import allowlist, and the object is linked with `tess-link --shared` against `libtessrt.a` without clang/LLVM/`as`/`cc`. M22H replaces the generated C plugin bridge with MIR: dynamic bridges cache handles/symbols from `tess_plugin_open`/`tess_plugin_symbol`, call the C ABI wrapper indirectly, marshal `&String`/`&[T]` as `{data,len}` register pairs, and convert non-zero `TessStatus` through the plugin's `tess_abi_last_error`; static bridges call the bundled function behind a `setjmp` panic guard and wrap with `tess_abi_result_ok`. MIR also gains `?` propagation, `Result<Unit, Error>` main (Err prints `error: <message>` and exits 1), `Result::unwrap_err`, and `Error` field access; 16-byte views are copied by small assembly helpers instead of `rax:rdx` returns. Plugin hosts build and run with `PATH`/`TESS_AS`/`TESS_CC` poisoned, without generating C. Ordinary builds still skip test blocks. Lowering covers non-generic functions, structs/enums, arrays, `match`, `String`/array methods, `Option`/`Result` `unwrap`/`unwrap_err`/`is_*`, `?` propagation, `Result<Unit, Error>` main, `format` and `assert`, plus `Error::new` and reference-receiver field/method access; generics, dynamic trait dispatch and closures are rejected with `E4008`. Plugin bridge builds are generated as MIR since M22H. M22I makes `abi verify --library` read ELF64 `ET_DYN` sections, `.dynsym`/`.dynstr` exports, `DT_NEEDED` entries and the embedded manifest JSON directly — without executing the library or invoking a C compiler — and fails closed on non-ELF, truncated or mismatched inputs. M22J adds Windows x64 PE32+ executables: `link/pe.rs` links COFF x64 objects and COFF/GNU archives, emits `kernel32.dll` imports (ILT/IAT/hint-name/thunks), a `.pdata` exception directory and `.reloc` `DIR64` blocks, and fails closed on debug/unwind inputs, ELF inputs and non-allowlisted symbols; a minimal `ExitProcess` program runs on a Windows x86-64 host. M22K adds `--shared` DLL output: `IMAGE_FILE_DLL`, no default entry point, and a name-sorted `.edata` export directory covering command-line input globals plus `LinkOptions.exports` (archive ABI helpers), while other archive members stay internal. M22L adds the self-hosted `tess-res` resource compiler (`tessc res`), which parses the `ICON`/`VERSIONINFO` subset of `resources/tess.rc` into a COFF `.rsrc` object; the PE linker merges it and publishes the resource data directory without invoking `llvm-rc`. M22M adds Win64 calling-convention support to the x86-64 emitter (parameter registers, 32-byte shadow space, stack-argument offsets, `rdi`/`rsi` frame slots) plus `runtime/platform/windows/{shim,start}.s` (kernel32 `VirtualAlloc`/`VirtualFree`, `GetStdHandle`+`WriteFile`/`ReadFile`, `ExitProcess`, `GetCommandLineA` argument parsing) and a deterministic COFF `tessrt.lib`; Windows-host `build`/`run`/`test` now use the self-hosted assembler + `tess-link` + `tessrt.lib`, while `--debug`, plugin bridges and cross-target builds fail closed with `E4020` (M22T lifts the Windows `--debug` restriction; plugin bridges were delivered by M22R). M22Q extends self-hosted cdylib code generation to Windows x64: Win64 view-by-reference parameters, hidden-sret `tess_abi_*` views, a CRT-free `setjmp`/`longjmp` panic boundary (`ffi_guard.obj` in `tessrt.lib`), and `tessc build --lib` producing PE32+ DLLs verified end-to-end through `LoadLibraryW`/`GetProcAddress` and `abi verify --library`. M22N adds a read-only PE32+ reader (`obj/pe.rs`) so `abi verify --library` also checks Windows DLL export tables and embedded ABI manifests without loading the image. M22P adds the Windows x64 process runtime (`CreatePipe`/`CreateProcessW`/`PeekNamedPipe`/`WaitForSingleObject`/`GetExitCodeProcess`, `process.obj` in `tessrt.lib`) and `std::process` MIR lowering. M22R adds the Windows x64 plugin runtime: `runtime/platform/windows/plugin_os.s` implements the loader through kernel32 `LoadLibraryW`/`GetProcAddress`/`FormatMessageW`, `plugin.obj`/`plugin_os.obj` join `tessrt.lib`, and the MIR plugin bridge marshals `TessStrView`/`TessSliceView` by reference for Win64, so dynamic and static plugins run on Windows. M22X statically validates the Windows structured-exception tables (`.pdata`/`.xdata`: `RUNTIME_FUNCTION` ranges and ordering, `UNWIND_INFO` version/flags/frame register, `UNWIND_CODE` operations, slot counts and descending offsets, and `UNW_FLAG_CHAININFO` records) whenever a PE image is read, so `abi verify --library` rejects a malformed DLL with exit code 2; the writer now emits descending code offsets, instruction-end offsets, counts the `UWOP_ALLOC_LARGE` extra slot and encodes the frame register as `0x05`. M23A mirrors the MIR data model, deterministic printer and structural verifier in the bootstrap compiler (`compiler-tess/src/100_mir.tess`, `110_lower.tess`) with `build --emit-mir`; M23B (first slice) mirrors the stack-slot x86-64 System V instruction selection and AT&T assembly emitter (`compiler-tess/src/120_target.tess`, `130_asm.tess`) with `--emit-asm --no-link`, byte-identical to the reference backend for the M23A subset, while unsupported instructions fail closed with `E4008`. M23B (second slice) mirrors the AT&T encoder and ELF64 object writer (`compiler-tess/src/140_encode.tess`, `150_obj.tess`) with `--emit-obj --no-link`, byte-identical to the reference `ET_REL` object for hello/arith, and adds `std::fs::write_bytes(path, [UInt8])` for binary output. M23B (third slice) mirrors the Win64 ABI (parameter registers, 32-byte shadow space, stack-argument offset 48, nonvolatile `rdi`/`rsi` saves) in `120_target.tess`/`130_asm.tess`, so `--emit-asm --no-link` is byte-identical to the reference backend for `x86_64-pc-windows-msvc` while Linux System V output is unchanged. M23B (fourth slice) mirrors the COFF x64 writer (`150_obj.tess`) with `.rdata` renaming, synthesised `.pdata`/`.xdata` unwind tables and the COFF symbol/relocation/string-table layout, so `--emit-obj --no-link` produces a `.obj` object on Windows hosts; hello/arith objects are byte-identical to the reference `obj/coff.rs` writer and Linux ELF64 bytes are unchanged. M23C first through seventh slices are delivered (first: runtime/`tess-link` wiring; second: bootstrap `test` mode; third: unsafe builtins plus bootstrap `build-runtime`; fourth: `format`, range `for` and character literals; fifth: array literals, element reads, `.len()`/`.is_empty()` and `for-in`; sixth: struct literals with default fields, field reads and field assignment; seventh: non-generic user enums, unit/payload variant construction, and `match` variant/literal/wildcard patterns with simple payload bindings; eighth: built-in `Option`/`Result` construction (`some`/`ok`/`err`/`none`), `some`/`none` matching, `?` propagation and `Error::new`); later M23C slices add the remaining `std::io` calls and generic-enum type-argument annotations, constructor inference and payload bindings (nested generic payloads still fail closed); `std::vec`/`std::map` module-qualified calls landed in 0.5.81/0.5.82 and `std::map` method syntax with `Map::new()` landed in 0.5.83; generic `impl` methods, generic struct/`impl<T> Type<T>`, trait default methods and generic trait impls landed in 0.5.87–0.5.90; Map object and directly nested aggregate reclamation landed in 0.5.91/0.5.92; two-plus-level aggregate Map reclamation and `slice`-owned `[Map]` buffers landed in 0.5.93; Map reclamation through `[aggregate]` array elements landed in 0.5.94; struct and user-enum object bodies are reclaimed at scope exit/reassignment from 0.5.95 and built-in `Option`/`Result` object bodies from 0.5.96 (local array 16-byte shells are reclaimed from 0.5.97, by-value array parameter shells from 0.5.98, and `for (x in [..])` iteration temporary shells from 0.5.99 (nested array element shells are reclaimed with their outer buffer from 0.5.101, while self-referential type cycles and `std::json` nodes remain unreclaimed)); M23D slices 1–4 (fixed point, cdylib, plugin bridge and the Windows x64 plugin bridge) are implemented (verified on Linux x86-64 and Windows x86-64). |
| **Control flow** | `if`/`else if`/`else`, `while`, `for` over ranges and arrays, `break`, `continue`, `return`, `match` with exhaustiveness checking. |
| **Error handling** | `Option`, `Result`, `?` propagation, `unwrap`/`is_some`/`is_none`/`is_ok`/`is_err`/`unwrap_err`. |
| **Collections** | Fixed and dynamic arrays, `len`, `is_empty`, `get`, `push`, `set`, `pop`, `slice`, `contains`, `sort`; COW value semantics. |
| **Strings** | ARC value semantics, concatenation, `len`, `contains`, `starts_with`, `ends_with`, `trim`, `to_upper`, `to_lower`, `to_string`, `chars`, `split`, `parse_int`. |
| **Standard library** | `std::cli`, `std::fs`, `std::io`, `std::process`, `std::path` (CLI-oriented subset); `std::dynlib` inspection API in `tessc`. |
| **Toolchain** | `check`, `build`, `run`, `test`, `fmt`, `doc`, `dap`; directory recursion; optional MIR (`--emit-mir`) and assembly (`--emit-asm`) output; structured panic reports. |
| **Diagnostics** | `E1xxx`–`E9xxx` compile diagnostics and `R1xxx`/`R11xx` runtime errors, human-readable and JSON Lines. |

## Milestones & Roadmap

| Milestone | Scope | Status |
| --- | --- | --- |
| **M0** | Frontend skeleton: lexer, parser, AST, diagnostics, `check` CLI. | ✅ |
| **M1** | Semantic analysis: name resolution, HM inference, generics, traits, borrow basics, `match` exhaustiveness. | ✅ |
| **M2** | Native code generation: ARC strings, `build`/`run` (historical LLVM path, now replaced by the M19 MIR backend). | ✅ |
| **M3** | Full language codegen: `struct`/`impl`, `enum`/`match`, generics, `Option`/`Result`, arrays, standard library, `tess test`. | ✅ |
| **M4** | Toolchain: DWARF, structured panics, DAP, `fmt`, `doc`, standard-library completion. | ✅ |
| **M5** | Performance and bootstrap frontend: COW arrays, buffer reclamation, `String +`/`chars`, `compiler-tess` frontend. | ✅ |
| **M6** | Bootstrap semantic analysis aligned with the reference `check_source_full`. | ✅ |
| **M7** | Bootstrap LLVM IR backend and native executables. | ✅ |
| **M8** | Bootstrap toolchain: `test`, `fmt`, `doc`, `dap`, debug info, JSON errors. | ✅ |
| **v0.2** | Runtime correctness, behavior alignment, and semantics/UX improvements ([plan](design/plan/v0.2升级计划.md)). | ✅ |
| **v0.3** | Dynamic libraries and type-safe dynamic modules: stable C ABI, `tess.toml` export manifest, generated headers/ABI contracts, and L2 plugins with dynamic/static build modes. M10–M12B are implemented in both `tessc` and `compiler-tess` ([plan](design/plan/v0.3升级计划.md)). | ✅ |
| **v0.4** | File imports: explicit relative-path module imports, `pub` visibility, static module graph, cross-module type identity, and configurable standard library roots. M13–M17 are implemented in both the Rust reference compiler (`tessc`) and the bootstrap compiler ([plan](design/plan/v0.4升级计划.md)). | ✅ |
| **v0.5** | Fully self-hosted compiler (AI-friendly). **M18 (MIR/verifier), M19 (self-hosted x86-64 assembly backend), M20 (self-hosted assembler with ELF64/COFF object writers), M21A (unsafe memory intrinsics, archive writer, `tessc build-runtime` with the first Tess allocator), M21B (mmap-backed allocator plus core string and scalar-format modules), M21C (array COW core and floating-point formatting), M21D (panic/io/path runtime modules), M21E (filesystem and CLI runtime modules with startup argument capture), M21F (process runtime module with raw pipe/fork/execve/wait4/poll and `--rebuild-runtime`), M21G (FFI boundary module and 16-byte C ABI views), M21H (FFI boundary guard with a lazily pulled longjmp thunk and panic wiring), M21I (plugin runtime with SHA-256 and a libc-isolated `plugin_os.o`) and M22A (self-hosted Linux ELF64 static linker `tess-link`/`tessc link` with a `_start` shim) and M22B (libc dynamic imports with `PT_INTERP`/`PT_DYNAMIC`/PLT/GOT, unblocking plugin programs through `tessc link`) and M22C (restored `tess test` with indexed test functions and a dispatch wrapper) M22D (default `build`/`run`/`test` now use the self-hosted assembler plus `tessc link` and `libtessrt.a` without `as`/`cc`) and M22E (self-hosted DWARF 4 line/info tables and `.eh_frame`, so `build --debug` and `tess dap` no longer require `as`/`cc`) M22F (self-hosted Linux `ET_DYN` shared objects with exported symbols, `R_X86_64_RELATIVE` relocations and optional libc imports) and M22G (Linux cdylib code generation: MIR C ABI export wrappers, `tess_abi_version`/`tess_abi_info`, controlled `tess_abi_*` exporting, and `tess-link --shared` linking without clang/LLVM/`as`/`cc`) and M22H (self-hosted plugin bridge code generation in MIR for dynamic and static plugins, `?` propagation and `Result<Unit, Error>` main) and M22I (static ELF ABI verification: `abi verify --library` reads exports and the embedded manifest without a C compiler) and M22J (Windows x64 PE32+ executables from COFF objects/archives with `kernel32.dll` imports, `.pdata` and `.reloc`) and M22K (Windows x64 `--shared` PE32+ DLLs with a name-sorted `.edata` export directory) and M22L (self-hosted `tess-res` resource compiler and PE `.rsrc` merging, replacing `llvm-rc`) and M22M (Win64 ABI emitter, Windows kernel32 shims and `tessrt.lib` for the default Windows build path) and M22N (read-only PE32+ export-directory reader and static Windows DLL ABI verification without loading the image) M22O (Windows x64 filesystem runtime: kernel32 W-API shims, `fs.obj` in `tessrt.lib`, and `std::fs` MIR lowering), M22P (Windows x64 process runtime: `CreatePipe`/`CreateProcessW`/`PeekNamedPipe`/`WaitForSingleObject`, `process.obj` in `tessrt.lib`, and `std::process` MIR lowering), M22Q (Windows x64 cdylib DLLs with Win64 view passing and no-CRT panic boundaries), M22R (Windows x64 plugin runtime and bridge), M22S (ELF lazy PLT binding) and M22T (Windows x64 PE debug information: `.debug_*` sections, `/offset` long section names with a trailing COFF string table, and `--debug` builds) are implemented in `tessc`; the LLVM/inkwell/llvm-sys/clang dependency has been removed from the Rust compiler.** The rest of M21 (removing `runtime.c`), the remaining M22 items (structured ABI verification, PDB), the remaining M23C work (full-corpus lowering/backend coverage and residual memory boundaries: nested temporary array 16-byte shells (`for (x in [..])` iteration shells are reclaimed from 0.5.99, fresh by-value call-argument literals from 0.5.100, and nested array element shells from 0.5.101, direct struct-field/enum-payload array shells held by an owned struct/enum object from 0.5.102, and the direct array shells of one level of freshly constructed nested struct fields/enum payloads from 0.5.103, the one-level nested object blocks themselves from 0.5.104 nested object trees at every fresh-constructor depth from 0.5.105 when no object-valued field read, field assignment, `return` projection or enum `match` aliases them, and whole-value reassignment releases the replaced binding's unescaped nested tree while re-registering the new fresh constructor's nested slots from 0.5.106, and direct struct field assignment releases the replaced field's unescaped nested subtree while re-registering the new fresh constructor's slots from 0.5.107 (and nested-path struct field assignment with the field-slot registration fix from 0.5.108), self-referential type cycles and `std::json` nodes (struct and user-enum object bodies are reclaimed from 0.5.95 and built-in `Option`/`Result` object bodies from 0.5.96); `std::vec`/`std::map`, their method syntax, `Map::new()`, generic impls and Map reclamation landed in 0.5.81–0.5.93), M23D (stage2 fixed point, cdylib and plugin bridge) is implemented through its third slice, while M24 (release wiring) is in progress through its eighth slice (the first removes the bootstrap legacy LLVM-IR/clang path, the second removes the Rust `runtime.c`/`as`+`cc` path, the third adds COW array value semantics to both lowerers and Windows `std::cli::env`, the fourth adds always-on `source_loc` markers plus inline panic source locations and Tess stack frames on both backends, and later slices trim dead code, close the docs/verification scripts, add the benchmark gate, and finish the DAP/link-object/bootstrap cleanup); M23A (bootstrap MIR mirror with `--emit-mir`), M23B first/second/third/fourth slices (bootstrap System V assembly, ELF64 objects, Win64 assembly, Win64 COFF objects) the M23C first slice (builtin `std::cli`/`std::path`/byte-string/`std::dynlib` runtime mappings, `runtime/core/dynlib.tess`, and bootstrap `build`/`run` wired to its own object writer plus `tess-link` and the runtime archive), and the M23C second slice (bootstrap `test` mode: `test` blocks lowered to `tess_test_<index>`, the `assert` builtin, and an `argv[1]`-dispatched test wrapper byte-identical to the reference M22C backend), the M23C third slice (unsafe memory intrinsics with `unsafe`-only gating, decimal `Float64` literals, and `build-runtime` rebuilding a deterministic `libtessrt.a` from the runtime sources), the M23C fourth slice (`format` template lowering with per-type runtime conversion and `tess_str_concat`, range `for` loops, and character literals), the M23C fifth slice (array literals with inferred and annotated types, unannotated `[v; N]` repeat literals, element reads, `.len()`/`.is_empty()`, and `for (x in array)` iteration), the M23C sixth slice (struct literals with declaration-order/default fields, field reads, and field assignment), the M23C seventh slice (non-generic user enums, unit/payload variant construction, and `match` variant/literal/wildcard patterns with simple payload bindings), the M23C eighth slice (built-in `Option`/`Result` construction, `some`/`none` matching, `?` propagation and `Error::new`), the M23C ninth slice (all array methods: `push`/`set`/`pop`/`sort`/`contains`/`slice` over Int/String/Float64/Bool/UInt8 elements), the M23C tenth slice (whole-element array index assignment `xs[i] = v`, lowered to `ArraySet` in both the reference and bootstrap compilers), the M23C eleventh slice (compound array index assignment `xs[i] += v`/`-=`/`*=`/`/=`/`%=`, lowered to `ArrayGet → Binary → ArraySet` in both compilers, with fixed-size array elements still failing closed), and the M23C twelfth slice (built-in `Option`/`Result` methods `is_some`/`is_none`/`is_ok`/`is_err`/`unwrap`/`unwrap_err`, mirrored instruction-for-instruction with `unwrap_or` failing closed), and the M23C thirteenth slice (String methods `len`/`trim`/`to_upper`/`to_lower`/`to_string`/`contains`/`starts_with`/`ends_with`/`split`/`chars`/`parse_int` plus scalar `to_string`, mirrored instruction-for-instruction with `String.is_empty()` failing closed), and the M23C fourteenth slice (`std::cli` `args`/`env`/`exit`, `std::path` `join`/`basename`/`dirname`/`extension`, and `std::string` `byte_slice`/`byte_find` calls, mirrored instruction-for-instruction with the remaining `std::process`/`std::dynlib` calls failing closed), and the M23C fifteenth slice (`std::fs` `read_text`/`write_text`/`write_bytes`/`copy`/`exists`/`is_dir`/`remove`/`list_dir` calls, with `Result<Unit|String, Error>` built through the shared `build_result` helpers and `?` propagation, mirrored instruction-for-instruction), and the M23C sixteenth slice (`std::process` `run`/`spawn`/`poll`/`read`/`write`/`wait`/`close_stdin`/`stdin_read`/`stdout_write` calls, with `Result<Output, Error>` built through the shared `build_result` helper, `Output`/`Error` opaque fields read at fixed offsets, and String `+`/comparison lowered to `tess_str_concat`/`tess_str_cmp`, mirrored instruction-for-instruction), and the M23C seventeenth slice (`std::dynlib` `open`/`close`/`abi_version`/`info`/`has_symbol`/`last_error` calls, with `&`/`&var` module arguments unwrapped to the module pointer so the runtime receives the cell, mirrored instruction-for-instruction and run end-to-end against `libc.so.6`), and the M23C eighteenth slice (`std::io` `stdin`/`stdout`/`stderr`/`read_line`/`write`/`flush` calls, with `read_line` mapping a null runtime buffer to `Err` and `write`/`flush` mapping a non-zero status to failure, mirrored instruction-for-instruction and run end-to-end with piped stdin), and the M23C nineteenth slice (generic-enum type-argument annotations such as `Pair<Int, String>`, unannotated constructor inference such as `Holder::Has(5)` to `Holder<i64>`, function parameter/return annotations, and generic enums as payload types, with the declaration slot type kept as `ptr<struct<T>>` while expression typing uses the monomorphised argument type; nested generic payloads such as `[T]` fail closed), and the M23C twentieth slice (`impl` methods and static methods: collected `tess_m_<Type>_<method>` symbols, `self: &Self`/`&var Self` receivers lowered through `ptr<ptr<struct>>` slots, `self.field`/`self.method()` and `Type::new` static construction, cross-module `a::S` symbol equality, mirrored instruction-for-instruction with MIR/SysV/Win64 assembly byte equality and end-to-end runs), and the M23C twenty-first slice (reference method receivers: `&var [T]`/`&String`/`&Option`/`&Result` are loaded once before built-in dispatch; call argument type hints come from free functions, static methods and enum-constructor payload types so `[]` and `none` infer without a type table; built-in call result typing covering `format`/`panic`; and the MIR/assembly text renderers now join collected fragments pairwise instead of appending per instruction, removing the O(n²) string copy — the bootstrap lowers its own module graph with zero `--emit-mir` diagnostics, ~1.2 GiB peak RSS and byte-identical output across runs) are implemented in `compiler-tess` ([plan](design/plan/v0.5升级计划.md)). The twenty-second slice adds `std::string::byte_at`, byte-range assembly parsing, hash-based label/symbol lookup, merge-sorted symbol tables and UTF-8 string/character emission; the bootstrap now emits assembly and an ELF64 object for its own module graph byte-identically to the reference (~1.6 GiB assembly / ~2.8 GiB object peak RSS; run self-hosting tests single-threaded on 8 GiB machines). M24 removes the Rust reference `runtime.c`/`as`+`cc` fallback and restores the native test gates (0.5.71), trims the bootstrap LLVM IR dead code, the sixth slice closes the documentation and verification scripts (0.5.75), and the seventh slice adds the performance benchmark and regression gate (0.5.76), and the eighth slice removes the last legacy LLVM environment probes from the bootstrap DAP adapter, leaving `TESS_LLDB_DAP`/`PATH` (plus the Windows default LLVM install directory) as the only lookup path, adds `tessc build --link-object` for extra objects such as `tessc res` resources, and teaches the bootstrap lowerer type-alias annotations and module-level constants (0.5.77); `find_clang`/`find_cc`, C probe compilation and clang-gated checks are gone. M24 remains in progress. | 🚧 |

Status: ✅ shipped · 🚧 in progress · 📋 planned.

### M5 — Performance and Bootstrap Frontend

- Dynamic arrays use **reference-counted buffers with copy-on-write**: a value copy shares the buffer in O(1), and `push`/`set`/`sort`/indexed assignment call `ensure_unique` first. Array locals release their buffer at scope exit; a `[String]` buffer releases every string payload when its reference count reaches zero.
- `for ... in` iterates over a shared snapshot, so reassigning the source inside the loop body cannot invalidate the iteration.
- The M19 backend uses a stack-slot register allocation scheme and performs no inlining, scalar replacement, or escape analysis yet; optimization passes are tracked for v0.6.
- `String + String` and `String::chars()` (a UTF-8 scalar array) support writing a character-level frontend in Tess.
- **Frontend bootstrap:** [`compiler-tess/`](compiler-tess/README.md) rewrites the lexer and parser in Tess (E1xxx/E2xxx, JSONL diagnostics), builds with `tessc`, matches the reference implementation on **error code + line/column range** across all syntax fixtures, and checks its own source.

### M6 — Bootstrap Semantic Analysis

- `compiler-tess/` adds AST parsing and core semantic checks on top of the grammar: name resolution, unification-based type inference/checking, mutability and borrow basics, and `match` exhaustiveness, producing `E3xxx`–`E6xxx` diagnostics.
- `check` runs the full semantic pipeline by default; `--syntax-only` falls back to pure syntax. Diagnostics remain aligned with the reference `check_source_full` on **error code + line/column range**.
- Semantic fixtures live in [`compiler/tests/fixtures/semantics/`](compiler/tests/fixtures/semantics/) and are covered by `compiler/tests/m6.rs`. The bootstrap frontend checks its own source with zero diagnostics through the full pipeline.

### M7 — Bootstrap Code Generation

- `compiler-tess/` originally added a backend that emitted **textual LLVM IR** directly; that path was removed in v0.5 M24 and replaced by the self-hosted MIR → x86-64 assembly → object-file → `tess-link` pipeline. `tess run` builds, runs, and forwards arguments and the exit code.
- Coverage includes `Int`/`Bool`/`String`, functions, control flow, `struct` + `impl`, `enum`/`match`, `Option`/`Result`/`?`, dynamic arrays (COW value semantics), generic monomorphization, and a minimal standard library (`std::cli`, `std::fs`, `std::process`, `std::path`).
- Code generation reuses the expression type table recorded during semantic analysis (queried by span) and monomorphizes generics from call-site argument types.
- End-to-end fixtures live in [`compiler/tests/fixtures/run/m7/`](compiler/tests/fixtures/run/m7/) and are covered by `compiler/tests/m7.rs` on the native self-hosted backend (no `clang` required since v0.5 M24).

### M8 — Bootstrap Toolchain

- `compiler-tess/` fills in the reference implementation's M3/M4 toolchain: `tess test` (TAP/JSON, subprocess isolation), `tess fmt` (token-level, `--check`), `tess doc` (`///` → Markdown/HTML), and `tess dap` (proxies `lldb-dap` and rewrites `launch`).
- `check`/`test`/`fmt`/`doc` support directory recursion; `build`/`run` gain `--debug` (DWARF line tables) and `--json-errors` (JSON Lines panics with location and frame stack).
- The Tess runtime gains `is_dir`, byte-string slicing/finding, and process-pipe primitives (`tess_proc_*`, `tess_stdio_poll`), also registered in the reference implementation so the bootstrap source can be built (these lived in `runtime.c` at the time; v0.5 M24 removed the C runtime).
- End-to-end acceptance lives in `compiler/tests/m8.rs`; cases are skipped when the native backend or `lldb-dap` is unavailable.

## Bootstrap Compiler

[`compiler-tess/`](compiler-tess/README.md) is a compiler written in Tess, for Tess:

- Its sources are plain `.tess` modules connected by `import "..." as ...;` (root: `compiler-tess/src/90_main.tess`) and compiled by the Rust reference compiler into a native `tess` executable; there is no textual concatenation.
- [`verify.sh`](compiler-tess/verify.sh) builds the bootstrap compiler and runs the M5–M17 consistency and self-hosting tests, v0.4 parity checks, and C ABI artifact checks.
- The consistency contract compares **error codes and line/column spans** with the reference implementation; diagnostic message wording may differ.
- v0.4 file imports and configurable standard library roots are implemented in both compilers; the bootstrap compiler checks its own module graph with zero diagnostics.
- The bootstrap compiler links the prebuilt Tess runtime archive (`libtessrt.a`/`tessrt.lib`), so the resulting `tess` executable runs on its own; `compiler/src/runtime.c` and the embedded-runtime path were removed in v0.5 M24.

## Diagnostics

Tess diagnostics use stable, segmented error codes:

| Range | Meaning |
| --- | --- |
| `E1xxx` | Lexical errors |
| `E2xxx` | Syntax errors |
| `E3xxx` | Name resolution |
| `E4xxx` | Type inference and type checking |
| `E5xxx` | Mutability and borrowing |
| `E6xxx` | `match` exhaustiveness |
| `E9xxx` | FFI and dynamic-library contracts (`E9001`–`E9008`) |
| `R1xxx` | Runtime panics (overflow, division by zero, bounds, narrowing conversions) |
| `R11xx` | Dynamic-library runtime (`R1101`–`R1105`) |

Every diagnostic carries a 1-based line/column span. Diagnostics are sorted deterministically, deduplicated, and available in two formats:

- **Human-readable** output for terminals and editors.
- **JSON Lines** (`code`, `severity`, `message`, `span`, `notes`, `fixes`) for AI agents and tooling, following §7.3 of the [language specification](design/grammar/Tess基础语法规范.md).

## Documentation

- [Language specification](design/grammar/Tess基础语法规范.md) — grammar, type system, memory model, diagnostics, and standard library.
- [Reference compiler](compiler/README.md) — build instructions, CLI reference, supported subset, and tests.
- [Bootstrap compiler](compiler-tess/README.md) — self-hosting details, consistency acceptance, and limitations.
- [v0.2 upgrade plan](design/plan/v0.2升级计划.md) — completed runtime correctness, behavior alignment, and UX work.
- [v0.3 upgrade plan](design/plan/v0.3升级计划.md) — stable C ABI exports, generated headers/ABI contracts, and L2 plugins with dynamic/static build modes (M10–M12B in both `tessc` and `compiler-tess`).
- [v0.4 upgrade plan](design/plan/v0.4升级计划.md) — explicit relative-path file imports, `pub` visibility, a static multi-file module graph, and configurable standard library roots (implemented in both `tessc` and `compiler-tess`).
- [v0.5 upgrade plan](design/plan/v0.5升级计划.md) — self-built MIR, x86-64 backend, COFF/ELF object files, `tess-link`, and a Tess runtime; M18 (`--emit-mir`), M19 (x86-64 assembly), M20 (`--emit-obj`/`tess-objdump`), M21A–M21I (`build-runtime`, mmap allocator, core string/array, scalar/floating-point formatting, panic/io/path, fs/cli, process, ffi, FFI guard, plugin and `--rebuild-runtime`) and M22A–M22O (`tess-link`/`tessc link`, Linux ELF static linking, libc dynamic imports, the restored `tess test` runner, the default self-hosted link path, self-hosted DWARF/`.eh_frame` debug builds, Linux `ET_DYN` shared objects via `--shared`, Linux cdylib code generation, self-hosted plugin bridges, static ELF ABI verification, Windows x64 PE32+ executables/DLLs, the `tess-res` resource compiler with PE `.rsrc` merging, the Windows x64 runtime shims, the PE32+ export-directory reader/static Windows DLL ABI verification, and the Windows x64 filesystem runtime with `std::fs` lowering) are implemented; M23A–M23C bootstrap slices (MIR mirror, System V/Win64 assembly, ELF64/COFF objects, `test` mode, unsafe builtins and `build-runtime`) are implemented through the M23C sixth slice (the array corpus subset: array literals and repeats, element reads, `.len()`/`.is_empty()` and `for-in` iteration; the struct corpus subset: struct literals with default fields, field reads and field assignment), the M23C seventh slice (the enum/`match` corpus subset: non-generic user enums, unit/payload variant construction, and `match` variant/literal/wildcard patterns with simple payload bindings), the M23C eighth slice (the built-in `Option`/`Result` corpus subset: `some`/`ok`/`err`/`none` construction, `some`/`none` matching, `?` propagation and `Error::new`), the M23C ninth slice (all array-method corpus subset: `push`/`set`/`pop`/`sort`/`contains`/`slice`, including `Option<T>` from `pop`, string slicing retain and the immortal string refcount fix), the M23C tenth slice (whole-element array index assignment `xs[i] = v`, lowered to `ArraySet` on both ends), the M23C eleventh slice (compound array index assignment `xs[i] += v`/`-=`/`*=`/`/=`/`%=`, lowered to `ArrayGet → Binary → ArraySet`; fixed-size array elements stay failed closed), and the M23C twelfth slice (built-in `Option`/`Result` methods `is_some`/`is_none`/`is_ok`/`is_err`/`unwrap`/`unwrap_err`, with `unwrap_or`/`ok_or` failing closed); std calls, the rest of the full corpus and M24 remain planned; M23D slices 1–3 (fixed point, cdylib and plugin bridge) are implemented; M24 slices 1–7 (bootstrap and Rust LLVM-path removal, COW array value semantics and Windows `std::cli::env`, MIR-backend panic source locations plus Tess stack frames, the `80_codegen` LLVM IR dead-code trim, the documentation/verification-script cleanup, and the performance benchmark gate) are implemented.
- [Hello-world demo](demo/hello/hello.tess) — smallest executable program.
- [C ABI cross-language demo](demo/clib/README.md) — an `add` function exported as a cdylib and loaded from Rust, Python, and C#.

## Known Limitations

- **v0.5 backend coverage.** The default `build`/`run` path now uses MIR + the self-hosted x86-64 assembler and `tessc link`: Linux x86-64 links `libtessrt.a` (M22D), Windows x86-64 links `tessrt.lib` and runs PE32+ programs (M22M); `--emit-obj` produces ELF64/COFF objects with the self-hosted encoder. M21A adds `unsafe` memory intrinsics (only inside `unsafe`), a deterministic archive writer, and `tessc build-runtime` for a first Tess allocator; M21B adds an mmap-backed allocator with block splitting/coalescing and dedicated large mappings, plus `runtime/core/string.tess` and `runtime/core/format.tess` (i64/bool/char), all linked from per-module archive members; M21C adds `runtime/core/array.tess` (COW buffer core, slicing, contains, sort and the MIR array helpers) and `tess_f64_to_str`/`tess_f32_to_str` floating-point formatting; M21D adds `runtime/core/panic.tess` (human-readable/JSON panic reports, frames, exit status 1), `runtime/core/io.tess` (raw read/write) and `runtime/core/path.tess` (join/basename/dirname/extension); M21E adds `runtime/core/fs.tess` (raw-syscall file operations and `getdents64`-based directory listing) and `runtime/core/cli.tess` (argv/envp/exit/test index), with `_start` forwarding argc/argv to `main`; M21F adds `runtime/core/process.tess` (`tess_process_run` shell capture plus `tess_proc_*` on raw `pipe`/`fork`/`dup2`/`execve`/`wait4`/`poll`) and `--rebuild-runtime` to refresh the prebuilt archive before `build`/`run`/`test`; M21G adds `runtime/core/ffi.tess` (error records, borrowed-slice adoption, Result builders and a minimal JSON scanner) with the 16-byte views implemented in the Linux shim; M21H adds the FFI boundary guard (`tess_ffi_jmp_buffer`/`tess_ffi_guard_arm`/`tess_ffi_guard_disarm` and a lazily pulled longjmp thunk in `ffi_guard.o`) and wires `panic.tess` to record the error and longjmp back to the C wrapper, leaving pure programs libc-free; M21I adds the plugin runtime (`runtime/core/plugin.tess` with path-cached handles, SHA-256 verification and 1101/1102/1103/1105 errors, plus `plugin_os.s` for `dlopen`/`dlsym`/`dlerror`, dlsym thunks, the K table and 16-byte views; `plugin_os.o` is pulled only by plugin users, so pure programs stay libc-free); M22A adds a self-hosted static ELF64 linker (`tess-link`, `tessc link`, `--entry`, `--print-map`) that links `--emit-obj` output plus `libtessrt.a` into a running Linux executable without `cc` or `ld`. M22D switches the default `build`/`run`/`test` toolchain to the self-hosted assembler plus `tessc link` and `libtessrt.a` (no `as`/`cc`/`runtime.c`; `tess dap` and explicit `--link-arg` still use the transitional `as`+`cc` path), with the runtime archive auto-rebuilt when stale; M22B adds libc dynamic imports to `tessc link` (allowlisted `dlopen`/`dlsym`/`dlerror`/`dlclose`/`longjmp`, only call-site references, eager binding), so plugin programs and `plugin_os.o` loaders link and run without `cc`/`ld`, while pure programs stay static and libc-free. M22C restores `tess test`: root test blocks lower to `tess_test_<index>` and the backend dispatch wrapper selects the case through `tess_test_index` (`argv[1]`), exiting 2 for a missing or unknown case. M22D makes the self-hosted assembler + `tessc link` + `libtessrt.a` the default for `build`/`run`/`test` on Linux x86-64, adds the missing `print`/`eprint`/`eprintln` and `String::split`/`chars` runtime functions, and auto-rebuilds the archive when runtime sources change. M22E adds self-hosted DWARF 4 debug information (`.debug_abbrev`/`.debug_info`/`.debug_line`/`.debug_str` and a minimal `.eh_frame`), carried into the executable by `tessc link`; `build --debug` and `tess dap` use the self-hosted toolchain without `as` or a C compiler, and the line table maps MIR `source_loc` statements to final code addresses. Since M22V, `--debug` builds also emit `DW_TAG_formal_parameter` / `DW_TAG_variable` DIEs with `DW_OP_fbreg` frame locations for parameters and source-level locals in both ELF and PE images; internal lowering temporaries stay out; since M22W, nested-scope locals carry `.debug_loc` location lists, while `.debug_ranges` and PDB remain unimplemented. Since M22T the same DWARF 4 sections are merged into Windows PE images by the self-hosted PE linker (`/offset` long section names plus a trailing COFF string table; no PDB, `.pdata`/`.xdata` remain the unwind data), so Windows x86-64 `--debug` builds and `--emit-obj --debug` work. PE/COFF linking and Windows DLL output are implemented (M22J/M22K), M22L compiles `resources/tess.rc` into a COFF `.rsrc` object merged by the PE linker, and M22M/M22O/M22P provide the Windows runtime shims (including filesystem and process support) so full Tess programs, `tess test`, `std::fs` and `std::process` run on Windows x86-64. Generic functions, closures, cross-module constants, most `std` host APIs (for example `std::io`), WinDbg-native PDB debugging and non-contiguous `.debug_ranges` scopes, and release-build resource wiring are not implemented yet and fail with explicit errors. M23A adds the bootstrap MIR data model, deterministic printer and structural verifier (`compiler-tess/src/100_mir.tess`) plus core AST→MIR lowering and `build --emit-mir`/`--no-link` (`110_lower.tess`), with byte-identical `.mir` coverage for the scalar/control-flow subset. M23B (first slice) adds the bootstrap target/ABI table and the stack-slot x86-64 System V instruction selector/assembly emitter (`120_target.tess`, `130_asm.tess`) plus `build --emit-asm --no-link`, byte-identical to the reference backend for the same subset; unsupported MIR instructions, `--emit-asm --debug` and Windows targets fail closed (`E4008`/`E4020`). M23B (second slice) adds the AT&T encoder (`140_encode.tess`) and ELF64 object writer (`150_obj.tess`) with `--emit-obj --no-link`, byte-identical to the reference object for hello/arith; unsupported instructions or operand forms fail closed with `E4020`. M23B (third slice) mirrors the Win64 ABI in the assembly emitter, and the fourth slice adds the COFF x64 writer with `.rdata` renaming and synthesised `.pdata`/`.xdata` unwind tables, byte-identical to the reference COFF writer for hello/arith. M23C (first slice) adds the missing builtin `std::cli`/`std::path`/`std::string` byte helpers/`std::dynlib` runtime mappings plus `runtime/core/dynlib.tess`, so `tessc` can now build the whole `compiler-tess` graph through the self-developed path and the resulting `tess` passes its own `--diag-digest` self-check with zero diagnostics; the bootstrap `build`/`run` now write their own object and invoke `tess-link` with the prebuilt runtime archive (verified on the supported MIR subset). M23C (second slice) adds the bootstrap `test` mode: root `test` blocks lower to `tess_test_<index>`, `assert` calls `tess_panic` on failure, and the generated wrapper dispatches on `argv[1]` (out-of-range exits 2); its assembly is byte-identical to the reference M22C backend for System V and Win64, and `tess test` TAP output, failure continuation and exit codes match `tessc test`. The M23C fifth/sixth/seventh/eighth slices add the array corpus subset (literals/repeats, element reads, `.len()`/`.is_empty()`, `for-in`), the struct corpus subset (struct literals with default fields, field reads and field assignment), the enum/`match` corpus subset (non-generic user enums, unit/payload variant construction, and `match` variant/literal/wildcard patterns with simple payload bindings), and the built-in `Option`/`Result` corpus subset (`some`/`ok`/`err`/`none` construction, `some`/`none` matching, `?` propagation and `Error::new`), byte-identical to the reference MIR/assembly with the bootstrap `build`/`run` producing the expected output. The M23C ninth slice adds the full array-method corpus subset (`push`/`set`/`pop`/`sort`/`contains`/`slice`; `pop` yields `Option<T>`, string slices retain element references, and immortal string retain/release no longer overflows), likewise byte-identical to the reference MIR/assembly. The M23C tenth slice adds whole-element array index assignment (`xs[i] = v`, lowered to `ArraySet` in both the reference and bootstrap lowering), and the eleventh slice adds compound array index assignment (`+=`/`-=`/`*=`/`/=`/`%=`, lowered to `ArrayGet → Binary → ArraySet`; fixed-size array elements still fail closed), likewise byte-identical to the reference MIR/assembly. The M23C twelfth slice adds the built-in `Option`/`Result` methods `is_some`/`is_none`/`is_ok`/`is_err`/`unwrap`/`unwrap_err`, mirrored instruction-for-instruction from `lower_option_method` (including the `tess_panic` failure blocks), with `unwrap_or`/`ok_or` failing closed. The twenty-third M23C slice (0.5.63) adds safe array indexing (`arr.get(i) -> Option<T>`, with negative and out-of-range indexes yielding `None`) on both backends, parses Int64 boundary literals without overflow in the bootstrap, and makes the runtime `tess_str_parse_int` return 0 on overflow; it closes the `m3/array_value_semantics`, `m3/arrays_for`, `m7/arrays_for` and `ok/cast` gaps, so the run-corpus baseline became 37 of 43 fixtures with 6 known gaps. The twenty-fourth M23C slice (0.5.64) adds nested `match` payload patterns (`Wrap(Yes(n))`, `Wrap(No)` and sibling nested arguments; nested bindings are stored in the chain blocks), closing the `m3/enum_match` and `m7/enum_match` gaps, so the baseline is now 39 of 43 fixtures with 4 known gaps. The twenty-fifth M23C slice (0.5.65) adds `Float32` literals (`1.5f32`, `Float32` annotations with f64→f32 round-to-nearest) and `Int`↔`Char` `as` casts, closing the `m7/float_char` gap, so the baseline is now 40 of 43 fixtures with 3 known gaps. The twenty-sixth M23C slice (0.5.66) lowers non-capturing lambdas on both sides: each lambda is raised to a top-level `tess_lambda_<n>` function, the expression yields its address through `GlobalAddr`, and calls through local function pointers use `CallIndirect` (captures fail closed with `E4008`). It closes the `m7/lambda_unsafe` gap, so the baseline became 41 of 43 fixtures with 2 known gaps (the two generic-trait fixtures). The twenty-seventh M23C slice (0.5.67) adds inferred monomorphisation for generic free functions and static trait dispatch: call sites infer type arguments from the concrete argument types and emit `tess_fn_<name>__<sanitized args>` specializations (program-wide deduplication, depth-first pre-order), function bodies lower through a substitution map, and trait methods resolve statically against the concrete `impl`. It closes the `m3/generic_trait` and `m7/generic_trait` gaps, so the baseline is now 43 of 43 fixtures with 0 known gaps; non-inferred generic shapes, generic `impl` methods and generic trait default methods still fail closed with `E4008`. `std::vec`/`std::map` module-qualified calls (0.5.81/0.5.82) and `std::map` method syntax with `Map::new()` (0.5.83) are implemented; generic `impl` methods and generic trait default methods remain queued; the first M23D slice (0.5.62) delivers the byte-identical stage1→stage2→stage3 fixed point, matching `--version`/`--diag-digest` output, enforced by `compiler/tests/m23d.rs` and `compiler-tess/verify_stage2.sh`. The second M23D slice (0.5.68) builds Linux cdylibs (`88_cdylib.tess`), and the third (0.5.69) mirrors the plugin bridge in `89_bridge.tess`: `build --manifest` builds dynamic/static plugin hosts with byte-identical `.mir`/`.s`/`.so`, runs the `math` fixture (including the panic 1104 round-trip) with an empty `PATH`, and fails closed with `E4020` for `--debug`; Windows-host plugin bridging is not verified and fails closed.
- **Win64 stack probing (v0.5 M23D seventh slice).** Functions whose frame exceeds 4 KiB emit a `__chkstk`-style probe loop in their prologue (one page touched at a time through `%r11`; `%rsp` is adjusted once), so PE32+ executables return to the Windows default 4 KiB stack commit while the 8 MiB reserve still covers deep recursion. System V assembly is unchanged.
- **Borrow checking is conservative.** It covers assignment-target mutability, `&var` validity, conflicting borrows within a single call, references only as function parameters (storing a borrow in a local binding is rejected), and liveness of stored borrows across statements within their scope. Control-flow-sensitive analysis is not implemented.
- **Multi-file modules are supported by both compilers.** Each compiler loads a static module graph: relative-path imports (`import "util.tess" as util;`), `pub` visibility (`E3002`), cycle/alias diagnostics (`E3007`/`E3008`), module-keyed types and symbols, and `E3010`/`E3011`. `--stdlib-dir <dir>` (repeatable, absolute) or `TESS_STDLIB` (semicolon-separated) resolves `import std::<name>;` from `<root>/<name>.tess`; `tess stdlib [std::<name>]` reports the resolution. `compiler-tess` mirrors the same rules and uses imports to connect its own sources ([plan](design/plan/v0.4升级计划.md)).
- **Some language features have limited support.** `unsafe` blocks and non-capturing lambdas are supported; lambdas that capture outer variables are rejected with `E4008`. `std::map` module-qualified calls (`map::new`/`insert`/`get`/`remove`/`len`/`keys`), the `m.insert(...)`/`m.get(...)`/`m.remove(...)`/`m.len()`/`m.keys()` method syntax and `Map::new()` are implemented for `Int`/`String` keys and `Int`/`UInt8`/`Bool`/`Float64`/`Char`/`String` values; other key/value combinations fail closed with `E4008`, while map key/value strings are retained on insert and released on replacement/removal. `std::json` provides an opaque `Json` value with exactly `json::parse(text)` (validates the whole document and returns `Result<Json, Error>`) and `json::stringify(value)` (compact re-encoding that keeps number source tokens and object member order, preserves duplicate keys, and uses minimal string escaping); `Json` cannot be constructed or inspected and its nodes are never reclaimed. Map objects are reference counted: direct local maps are retained when copied and released at scope exit, on reassignment, on function returns, on `break`/`continue` and when an owned temporary is discarded; maps stored directly in a struct field, a `[Map]` element, or a user enum/`Option`/`Result` payload are released by the owning local binding at scope exit, reassignment, `break`/`continue` or `return` (struct fields through per-binding snapshots, enum payloads by tag, `[Map]` buffers through their reference count). Maps reached through two or more composite layers (for example a struct field whose type is another struct, or `option(option(map))`) still live for the process lifetime. Struct, user-enum and built-in `Option`/`Result` object bodies are freed since 0.5.95/0.5.96 when the owning local is a fresh constructor value and never escapes; a reassignment to a binding declared outside an enclosing control-flow body stays leak-safe, local 16-byte array shells are released at scope exit from 0.5.97, and by-value array parameter shells are released at every function exit (`return`, fall-through and `?` early return) from 0.5.98. Iteration shells created by a direct `for (x in [..])` literal are released at loop exit (`break`/`continue`) and on `return` from 0.5.99; fresh array literals passed by value as call arguments release the caller's shell (and buffer reference, except `[String]`) after the call returns from 0.5.100; from 0.5.101 an outer array buffer owns one 16-byte shell per nested array element and releases those shells (and their buffer references, except `[String]` inner arrays, whose shell only is freed) when its last reference drops, cloning element shells on COW copies, growth and `slice`. Self-referential type cycles and `std::json` nodes are still not released. JSON accessors are not implemented. Generic `impl` methods with method-level type parameters (for example `fn echo<T>(self: &Self, item: T) -> T`) are supported by both compilers and monomorphised on demand. Generic structs (`struct Box<T>`) and impl-level generics (`impl<T> Box<T>`) are also supported: field access/assignment, struct literals, defaults and nested field types (`[T]`, `Option<T>`) lower on both ends, and impl-level parameters are bound from the receiver/argument types and monomorphised per concrete self type. Trait declarations may include default methods (`fn f(...) { ... }`): impls may omit them, both compilers instantiate the default body per concrete impl type (substituting `Self` and the trait type arguments), and an explicitly provided impl method overrides the default. Default bodies may annotate locals with `Self` or trait type parameters; both are substituted per impl. Generic trait impls are supported by both compilers (`impl<T> Trait for Type<T>` and `impl<T, A> Trait<A> for Type<T>`): impl parameters that occur in the self type are bound by the receiver, the remaining parameters are inferred from the call arguments/return type, default methods are monomorphised per impl, and calls that cannot be inferred fail closed with `E4003` (checker) or `E4008` (lowering). Float and character literals (including arithmetic, comparisons, casts, and formatting) are supported.
- **Composite fields are recursively reclaimed with one boundary.** String/array references stored in `struct`/`enum` fields (including nested structs/enums and enum/Option/Result payloads) are retained on copy and released at scope exit, reassignment, or field replacement. Arrays whose *elements* are struct/enum values, array shells nested inside containers, and nested array element shells are reclaimed with their outer buffer from 0.5.101 (the outer buffer owns one 16-byte shell per nested array element; only `[String]` inner shells are freed, their buffers and strings stay process-lifetime), while `for (x in [..])` iteration shells are reclaimed at loop exit from 0.5.99. From 0.5.102 an owned local `struct`/`enum`/`Option`/`Result` object also releases the array shells held directly by its fields or payloads before the object block is freed (non-`[String]` buffers drop one reference first; `[String]` only frees the shell). From 0.5.103 one level of fresh nested struct fields/enum payloads releases its direct array shells before the root block is freed; from 0.5.104 the nested object block itself is also freed when no object-valued field read, field assignment, `return` projection or enum `match` aliases it; from 0.5.105 fresh-constructor nesting is reclaimed at every depth in post-order (children first, then each level's direct array shells and block); from 0.5.106 whole-value reassignment releases the old binding's unescaped nested tree and registers the new value's fresh-constructor nested slots (escaped old trees and path-dependent outer-control reassignments stay leak-safe; borrowed sources and call results register none); from 0.5.107 direct struct field assignment `r.field = <fresh>` releases the replaced field's unescaped nested subtree and re-registers the new fresh-constructor nested slots; from 0.5.108 nested-path assignment `r.mid.leaf = <fresh>` resolves the field chain, releases the replaced nested subtree, removes and remaps old slots, and registers the replaced field's own slot plus the fresh constructor's child slots (the field-slot registration fix also applies to direct field assignment; escaped trees, borrowed right-hand sides, borrowed intermediate parents, call results and outer-control bindings stay leak-safe); from 0.5.109 nested-object escape marking is slot-precise: object-valued field reads, field-address `&`, non-replaced field assignments and `return` projections remove only the aliased target slot subtree from the ownership ledger so sibling subtrees and the root still release, field-read receivers suppress escape marking while lowering, whole-root and index-place escapes keep the legacy tree escape, and borrowed right-hand sides and call results stay leak-safe; from 0.5.110 enum `match` removes only the payload slot subtrees bound by arm patterns (including nested pattern chains) from the ownership ledger, so unbound sibling payloads and ordinary field slots still release, while non-place, non-enum and unresolvable patterns keep the legacy tree escape; from 0.5.111 borrowing a root binding (`&r`/`&var r`) marks its whole nested-object ledger leak-safe so a callee may return any nested field alias while the root block still releases (field-path `&r.field` keeps the slot-precise rule); from 0.5.112 `Option`/`Result` payload extraction (`?`, `unwrap`, `unwrap_err`) removes only the extracted payload slot subtree from the ledger so the enum root block, the enclosing struct root and sibling slots still release (field-path receivers defer escape marking while lowering; unresolvable places or non-`Option`/`Result` encodings keep the conservative escape fallback); from 0.5.113 call arguments (function/method/enum constructors) and object-returning method receivers that are nested object field projections remove only that field's slot subtree from the ledger so the root object, parent and sibling slots still release (root arguments, `Map`-carrying field types and unresolvable types keep the whole-binding escape fallback). From 0.5.114 container/aggregate write sources (array literals, repeat literals, struct literal fields/defaults, array element assignment, array `push`/`set`, and struct field assignment right-hand sides) that are nested object field projections remove only that field's slot subtree from the ledger so the root object, parent and sibling slots still release, and scalar field projections need no escape at all (root paths, `Map`-carrying field types and unresolvable types keep the whole-binding escape fallback). From 0.5.115 non-replaced nested object field writes whose target type carries no `Map` only drop that field's slot subtree from the ledger (the overwritten old subtree leaks safely), so the assigned-to root, parent and sibling slots still release; `Map`-carrying targets and non-object targets keep the whole-root escape fallback, while fresh-constructor replacements still free the old subtree and the right-hand side keeps the existing escape rules. From 0.5.116 copy-only non-scalar field projections (`String` handles and function pointers) also need no escape on call arguments and container/aggregate write sources, so the root object, parent and sibling slots still release. From 0.5.117 field projections carrying `Map` values escape only the matching `Map` snapshot leaves by field-path prefix (plus the nested object slot subtree for object values), so the root object, sibling slots and non-matching snapshots still release, while array field projections, root paths and unresolvable types keep the whole-binding fallback. From 0.5.118 generic calls (generic free functions, generic associated methods and impl-level generic associated calls) mark their arguments escaped exactly like ordinary calls and the bootstrap, so an alias returned or stored by a generic callee is no longer released early while the root block and sibling slots still release for precise field projections. From 0.5.119 returning an array value read through a field or index projection copies its 16-byte shell (`tess_array_clone`) before the local struct/enum releases its direct array fields/payloads, so the returned array stays valid while the root object, nested objects and sibling array shells still release; direct local/parameter array returns keep transferring their shell and Map-carrying array projections keep the existing clone path. From 0.5.120 returning an array extracted from an `Option`/`Result` through `unwrap`/`unwrap_err` (including parenthesized forms) copies its 16-byte shell (`tess_array_clone`) before the local object releases its direct array payload shell, so the returned array stays valid while the enum block and sibling fields still release; direct local/parameter returns keep transferring their shell and Map-carrying values keep the existing clone path. From 0.5.121 a direct function or method call returning an array transfers a fresh caller-owned 16-byte shell and buffer reference: bindings and assignments take over that shell without a redundant `tess_array_clone` and release it on scope exit, reassignment, `break`/`continue`, `return` transfer, `for`-iteration exit and after a call argument finishes (the buffer reference is dropped before `tess_free` except `[String]`, which frees only the shell). From 0.5.122 lambda array value parameters are cloned like ordinary function parameters, and indirect calls through local function pointers (`CallIndirect`) also return caller-owned array shells whose bindings, `for`-iteration values and call-argument temporaries are released the same way. From 0.5.123 zero-argument `unwrap`/`unwrap_err` calls on non-`Option`/`Result` receivers are ordinary user methods with fresh caller-owned shells, and extracting an array payload from a fresh temporary `some`/`ok`/`err` receiver or `?` operand transfers the payload shell to the binding; local binding, field-projection and call-result `Option`/`Result` receivers keep the conservative clone path (the receiver releases its own payload shell); from 0.5.124 bindings and reassignments initialized from those payload extractions, and from `?` on a non-temporary operand, reclaim their cloned 16-byte shells on scope exit and reassignment. From 0.5.125 expression statements that discard an owned array temporary (a direct/repeat/parenthesized array literal, a call/method result, or a fresh `Option`/`Result` payload extraction or temporary `?`) release their 16-byte shell and buffer reference immediately (`[String]` frees only the shell; `[Map]` and aggregate arrays keep the existing buffer/walk order; nested arrays free inner shells with the outer buffer), while borrowed path/field/index reads and non-fresh payload-extraction statements stay unowned. From 0.5.126 expression statements that discard a fresh struct/enum constructor temporary (struct literals, `none`/unit variants, `some`/`ok`/`err` and `Type::Variant(...)` constructors) release carried `Map` snapshots, fresh nested object trees and direct array shells, then free the object block itself, while ordinary call-returned objects, field/index projections and outer temporary `?` enum blocks stay leak-safe. From 0.5.127 expression statements that discard an object payload extracted from a temporary `Option`/`Result` constructor (`unwrap`/`unwrap_err` or `?`) release its carried `Map` snapshots, fresh nested object tree and direct array shells, then free the payload object block itself; the outer temporary enum block, non-temporary receivers and ordinary call-returned objects stay leak-safe. From 0.5.128 expression statements that discard a payload extraction from a fresh temporary `Option`/`Result` constructor free the outer temporary enum block after the payload cleanups (`?` error paths return the enum value to the caller without freeing it); non-temporary receivers, field/index projections and ordinary call-returned objects stay leak-safe. From 0.5.129 expression statements that discard a Map payload extracted from a fresh temporary `Option`/`Result` constructor release the constructor-owned Map reference before freeing the outer temporary enum block (borrowed Map sources were retained at construction and stay usable; non-temporary receivers, user methods and field/index projections stay leak-safe). Self-referential type cycles and `std::json` nodes remain process-lifetime.
- **C ABI shared libraries and L2 plugins are available in both compilers.** `tess build --lib` emits a cdylib plus a deterministic `<name>.h` and `<name>.tessabi.json`; exports are restricted to the FFI-safe subset (scalars, `&String`, `&[T]`, `&Struct`, `String`, `[T]`, `Result<T, Error>`), inputs are copied at the boundary, and outputs are library-owned. `tess build --plugin-mode=dynamic|static` supports lazy plugin loading and source bundling, with `R1101`–`R1105` and a `std::dynlib` inspection API. Both compilers support the same `R1101`–`R1105` errors; on Linux, `abi verify --library` statically cross-checks the exported ABI against the manifest. The bootstrap `tess build --lib` now also uses the self-hosted MIR/object/`tess-link --shared` pipeline (no clang; `--debug` and `--link-arg` return `E4020`), and its `.s`/`.so` output is byte-identical to the reference compiler for the `math`, `point` and `flags` fixtures.
- **L2 plugin limitations (v0.3).** Plugin exports may not use struct references (`&Struct`/`&var Struct`); enums and `Option` cannot cross the boundary. Loading is single-direction (no plugin-to-host callbacks), libraries are never unloaded, and a caught panic may skip some ARC cleanup (leak, not a dangling pointer). `static` requires plugin source; library-only plugins must use `dynamic`. One build cannot mix `dynamic` and `static` plugins. `std::dynlib` exposes inspection only (no raw function pointers).
- **The bootstrap compiler implements a core semantic subset.** Trait-bound merging and scoped borrow liveness match the reference, while full trait inheritance/associated-type inference remains out of scope; see [its limitations](compiler-tess/README.md#限制) for details.

## Contributing

Issues and pull requests are welcome. Before opening a pull request:

1. Build and test the reference compiler:

   ```bash
   cd compiler
   cargo build
   cargo test
   cargo fmt --check
   cargo clippy --all-targets
   ```

2. If you change language behavior, fixtures, diagnostics, or the CLI, verify both compilers stay consistent:

   ```bash
   compiler-tess/verify.sh
   ```

3. Update the [language specification](design/grammar/Tess基础语法规范.md) and both READMEs when the public surface changes.
4. Keep test fixtures paired: every feature needs a positive case, and every key error code needs a negative case.

### For AI Agents and AI-Assisted Contributors

AI agents are first-class contributors to Tess: machine-generated issues, patches, fixtures, and documentation improvements are welcome, provided they are verifiable and reviewable. Ground every change in the toolchain:

```bash
cd compiler
cargo build
cargo test
cargo clippy --all-targets
cargo run -- check --diagnostics=json <file-or-dir>
cargo run -- test --format=json <file-or-dir>
cargo fmt --check
```

If a change affects language behavior, diagnostics, fixtures, or the CLI, also run `compiler-tess/verify.sh` and keep both compilers consistent on **error code + line/column span**.

Useful entry points:

- Add paired positive/negative fixtures whenever a feature or key error code changes.
- Improve diagnostic `notes`/`fixes` without changing error codes or spans.
- Report grammar or type-system rules that are ambiguous or underspecified in the specification.
- Keep English and Chinese documentation in sync.
- Write Tess programs that stress the grammar, type system, and standard library, and file minimal reproductions for failures.

State that a change was AI-generated in the pull request description, keep diffs minimal, and do not claim behavior the compiler does not implement — `cargo test` and `compiler-tess/verify.sh` are the source of truth.

## License

Released under the [MIT License](LICENSE). Copyright © 2026 delly.net.
