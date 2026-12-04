//! v0.5 M22F tests: self-hosted Linux shared objects (`ET_DYN`).
//!
//! The system `cc` is used only to build and run the `dlopen`/`dlsym` probe
//! (a test oracle); the product link path is `tessc link --shared` alone.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use tessc::asm;
use tessc::obj::ObjectFormat;

fn tessc() -> Command {
    Command::new(env!("CARGO_BIN_EXE_tessc"))
}

fn runtime_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("runtime")
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir =
        std::env::temp_dir().join(format!("tess-m22f-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run_ok(command: &mut Command) -> String {
    let output = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run command");
    assert!(
        output.status.success(),
        "command failed: {:?}\nstdout: {}\nstderr: {}",
        command,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).to_string()
}

fn write_object(dir: &Path, name: &str, source: &str) -> PathBuf {
    let object = asm::assemble(source, ObjectFormat::Elf64).expect("assemble test object");
    let bytes = object.write().expect("encode test object");
    let path = dir.join(name);
    fs::write(&path, bytes).expect("write test object");
    path
}

fn read_u16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn read_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn read_u64(bytes: &[u8], at: usize) -> u64 {
    let mut value = [0u8; 8];
    value.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(value)
}

#[derive(Debug)]
struct ProgramHeader {
    p_type: u32,
}

fn program_headers(bytes: &[u8]) -> Vec<ProgramHeader> {
    let phoff = read_u64(bytes, 32) as usize;
    let phentsize = read_u16(bytes, 54) as usize;
    let phnum = read_u16(bytes, 56) as usize;
    (0..phnum)
        .map(|index| {
            let at = phoff + index * phentsize;
            ProgramHeader {
                p_type: read_u32(bytes, at),
            }
        })
        .collect()
}

#[derive(Debug)]
struct Section {
    name: String,
    offset: u64,
    size: u64,
    entsize: u64,
}

fn sections(bytes: &[u8]) -> Vec<Section> {
    let shoff = read_u64(bytes, 40) as usize;
    let shentsize = read_u16(bytes, 58) as usize;
    let shnum = read_u16(bytes, 60) as usize;
    let shstrndx = read_u16(bytes, 62) as usize;
    let strtab_at = shoff + shstrndx * shentsize;
    let strtab_off = read_u64(bytes, strtab_at + 24) as usize;
    let strtab_size = read_u64(bytes, strtab_at + 32) as usize;
    let strtab = &bytes[strtab_off..strtab_off + strtab_size];

    (0..shnum)
        .map(|index| {
            let at = shoff + index * shentsize;
            let name_at = read_u32(bytes, at) as usize;
            let name = strtab[name_at..]
                .split(|byte| *byte == 0)
                .next()
                .unwrap_or_default();
            Section {
                name: String::from_utf8_lossy(name).to_string(),
                offset: read_u64(bytes, at + 24),
                size: read_u64(bytes, at + 32),
                entsize: read_u64(bytes, at + 56),
            }
        })
        .collect()
}

fn dynamic_symbol_names(bytes: &[u8]) -> Vec<String> {
    let sections = sections(bytes);
    let dynsym = sections
        .iter()
        .find(|section| section.name == ".dynsym")
        .expect(".dynsym section");
    let dynstr = sections
        .iter()
        .find(|section| section.name == ".dynstr")
        .expect(".dynstr section");
    let strtab = &bytes[dynstr.offset as usize..(dynstr.offset + dynstr.size) as usize];
    let entsize = if dynsym.entsize == 0 {
        24
    } else {
        dynsym.entsize
    } as usize;
    let count = dynsym.size as usize / entsize;
    (1..count)
        .map(|index| {
            let at = dynsym.offset as usize + index * entsize;
            let name_at = read_u32(bytes, at) as usize;
            let name = strtab[name_at..]
                .split(|byte| *byte == 0)
                .next()
                .unwrap_or_default();
            String::from_utf8_lossy(name).to_string()
        })
        .collect()
}

fn find_section<'a>(sections: &'a [Section], name: &str) -> Option<&'a Section> {
    sections.iter().find(|section| section.name == name)
}

fn build_probe(dir: &Path, source: &str) -> Option<PathBuf> {
    let source_path = dir.join("probe.c");
    fs::write(&source_path, source).expect("write probe");
    let probe = dir.join("probe");
    let compile = Command::new("cc")
        .arg("-o")
        .arg(&probe)
        .arg(&source_path)
        .arg("-ldl")
        .output();
    match compile {
        Ok(output) if output.status.success() => Some(probe),
        Ok(output) => {
            eprintln!(
                "skipping shared-object probe: cc failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            None
        }
        Err(error) => {
            eprintln!("skipping shared-object probe: cc not available ({error})");
            None
        }
    }
}

#[test]
fn shared_object_exports_pub_functions_and_runs_from_c_probe() {
    let dir = temp_dir("exports");
    let source = dir.join("libdemo.tess");
    fs::write(
        &source,
        "pub fn add(a: Int, b: Int) -> Int {\n    return a + b;\n}\n\nfn secret() -> Int {\n    return 7;\n}\n\nfn main() -> Unit {\n    return;\n}\n",
    )
    .expect("write source");

    let object = dir.join("libdemo.o");
    run_ok(
        tessc()
            .current_dir(&dir)
            .arg("build")
            .arg("--emit-obj")
            .arg("--no-link")
            .arg("-o")
            .arg(&object)
            .arg("libdemo.tess"),
    );

    let archive = dir.join("libtessrt.a");
    run_ok(
        tessc()
            .env("TESS_RUNTIME_DIR", runtime_dir())
            .arg("build-runtime")
            .arg("-o")
            .arg(&archive),
    );

    let library = dir.join("libdemo.so");
    run_ok(
        tessc()
            .arg("link")
            .arg("--shared")
            .arg("-o")
            .arg(&library)
            .arg(&object)
            .arg(&archive),
    );

    let bytes = fs::read(&library).expect("read shared object");
    assert_eq!(&bytes[..4], &[0x7f, b'E', b'L', b'F']);
    assert_eq!(read_u16(&bytes, 16), 3, "e_type must be ET_DYN");
    let headers = program_headers(&bytes);
    assert!(
        headers.iter().any(|header| header.p_type == 2),
        "PT_DYNAMIC must be present"
    );
    assert!(
        !headers.iter().any(|header| header.p_type == 3),
        "pure shared objects must not request an interpreter"
    );

    let names = dynamic_symbol_names(&bytes);
    assert!(
        names.iter().any(|name| name == "tess_fn_add"),
        "public function must be exported: {names:?}"
    );
    assert!(
        !names.iter().any(|name| name == "tess_fn_secret"),
        "non-public function must stay local: {names:?}"
    );
    assert!(
        !names.iter().any(|name| name == "tess_set_args"),
        "pulled archive members must not be exported: {names:?}"
    );

    // Same inputs must produce byte-identical shared objects.
    let library2 = dir.join("libdemo2.so");
    run_ok(
        tessc()
            .arg("link")
            .arg("--shared")
            .arg("-o")
            .arg(&library2)
            .arg(&object)
            .arg(&archive),
    );
    assert_eq!(
        fs::read(&library).unwrap(),
        fs::read(&library2).unwrap(),
        "shared-object output must be deterministic"
    );

    let Some(probe) = build_probe(
        &dir,
        r#"#include <dlfcn.h>
#include <stdio.h>
int main(int argc, char **argv) {
    void *handle = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    if (!handle) { printf("LOAD_ERROR %s\n", dlerror()); return 3; }
    long (*add)(long, long) = (long (*)(long, long)) dlsym(handle, "tess_fn_add");
    if (!add) { printf("SYMBOL_ERROR %s\n", dlerror()); return 4; }
    printf("RESULT %ld\n", add(20, 22));
    printf("HIDDEN %s\n", dlsym(handle, "tess_fn_secret") ? "visible" : "missing");
    dlclose(handle);
    return 0;
}
"#,
    ) else {
        return;
    };
    let output = Command::new(&probe)
        .arg(&library)
        .output()
        .expect("run probe");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "probe failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("RESULT 42"), "{stdout}");
    assert!(stdout.contains("HIDDEN missing"), "{stdout}");
}

#[test]
fn shared_object_relative_relocations_are_applied_by_the_loader() {
    let dir = temp_dir("relative");
    let object = write_object(
        &dir,
        "relative.o",
        ".text\n.globl tess_fn_marker\n.type tess_fn_marker, @function\ntess_fn_marker:\n\tleaq marker_slot(%rip), %rax\n\tret\n.data\n.globl marker_slot\nmarker_slot:\n\t.quad tess_fn_marker\n",
    );

    let library = dir.join("librelative.so");
    run_ok(
        tessc()
            .arg("link")
            .arg("--shared")
            .arg("-o")
            .arg(&library)
            .arg(&object),
    );

    let bytes = fs::read(&library).expect("read shared object");
    let sections = sections(&bytes);
    let rela_dyn = find_section(&sections, ".rela.dyn").expect(".rela.dyn section");
    assert_eq!(rela_dyn.size, 24, "one absolute site must be relocated");
    assert_eq!(read_u64(&bytes, rela_dyn.offset as usize + 8), 8); // R_X86_64_RELATIVE
    assert!(find_section(&sections, ".rela.plt").is_none());

    let Some(probe) = build_probe(
        &dir,
        r#"#include <dlfcn.h>
#include <stdio.h>
int main(int argc, char **argv) {
    void *handle = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    if (!handle) { printf("LOAD_ERROR %s\n", dlerror()); return 3; }
    void **slot = (void **) dlsym(handle, "marker_slot");
    void *function = dlsym(handle, "tess_fn_marker");
    if (!slot || !function) { printf("SYMBOL_ERROR %s\n", dlerror()); return 4; }
    printf("MATCH %s\n", *slot == function ? "yes" : "no");
    dlclose(handle);
    return 0;
}
"#,
    ) else {
        return;
    };
    let output = Command::new(&probe)
        .arg(&library)
        .output()
        .expect("run probe");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "probe failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("MATCH yes"), "{stdout}");
}

#[test]
fn shared_object_with_libc_import_links_and_loads() {
    let dir = temp_dir("libc");
    let object = write_object(
        &dir,
        "dynprobe.o",
        ".text\n.globl tess_fn_dynprobe\n.type tess_fn_dynprobe, @function\ntess_fn_dynprobe:\n\tsubq $8, %rsp\n\tcall dlerror\n\taddq $8, %rsp\n\txorl %eax, %eax\n\tret\n",
    );

    let library = dir.join("libdyn.so");
    run_ok(
        tessc()
            .arg("link")
            .arg("--shared")
            .arg("-o")
            .arg(&library)
            .arg(&object),
    );

    let bytes = fs::read(&library).expect("read shared object");
    assert_eq!(read_u16(&bytes, 16), 3, "e_type must be ET_DYN");
    let headers = program_headers(&bytes);
    assert!(
        headers.iter().any(|header| header.p_type == 2),
        "PT_DYNAMIC"
    );
    assert!(
        !headers.iter().any(|header| header.p_type == 3),
        "shared libraries do not need PT_INTERP"
    );
    assert!(
        bytes
            .windows(b"libc.so.6".len())
            .any(|window| window == b"libc.so.6"),
        "DT_NEEDED=libc.so.6 must be recorded"
    );
    let sections = sections(&bytes);
    assert!(find_section(&sections, ".rela.plt").is_some());
    assert!(dynamic_symbol_names(&bytes)
        .iter()
        .any(|name| name == "dlerror"));

    let Some(probe) = build_probe(
        &dir,
        r#"#include <dlfcn.h>
#include <stdio.h>
int main(int argc, char **argv) {
    void *handle = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    if (!handle) { printf("LOAD_ERROR %s\n", dlerror()); return 3; }
    long (*probe)(void) = (long (*)(void)) dlsym(handle, "tess_fn_dynprobe");
    if (!probe) { printf("SYMBOL_ERROR %s\n", dlerror()); return 4; }
    printf("RESULT %ld\n", probe());
    dlclose(handle);
    return 0;
}
"#,
    ) else {
        return;
    };
    let output = Command::new(&probe)
        .arg(&library)
        .output()
        .expect("run probe");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "probe failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("RESULT 0"), "{stdout}");
}

#[test]
fn shared_object_rejects_undefined_symbols() {
    let dir = temp_dir("undefined");
    let object = write_object(
        &dir,
        "calls_missing.o",
        ".text\n.globl tess_fn_broken\n.type tess_fn_broken, @function\ntess_fn_broken:\n\tcall missing_symbol\n\tret\n",
    );
    let output = tessc()
        .arg("link")
        .arg("--shared")
        .arg("-o")
        .arg(dir.join("libbroken.so"))
        .arg(&object)
        .output()
        .expect("run link");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("undefined symbol"), "{stderr}");
    assert!(stderr.contains("missing_symbol"), "{stderr}");
    assert!(!dir.join("libbroken.so").exists());
}
