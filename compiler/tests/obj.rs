//! v0.5 M20 tests: self-hosted assembler, ELF64/COFF writers, `tess-objdump`.
//!
//! The GNU assembler/objcopy are used only as instruction-encoding oracles
//! for one test; linking and running use the self-hosted `tess-link` and
//! runtime archive (v0.5 M24 removed the `cc` path).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use tessrc::asm;
use tessrc::obj::{ObjectFile, ObjectFormat, RelocKind};

fn tessrc() -> Command {
    Command::new(env!("CARGO_BIN_EXE_tessrc"))
}

fn objdump() -> Command {
    Command::new(env!("CARGO_BIN_EXE_tess-objdump"))
}

fn fixture(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(relative)
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("tess-obj-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn emit_assembly(dir: &Path, fixture_name: &str) -> String {
    let output = dir.join("program");
    let status = tessrc()
        .arg("build")
        .arg("--emit-asm")
        .arg("--no-link")
        .arg("-o")
        .arg(&output)
        .arg(fixture(fixture_name))
        .output()
        .expect("run tessrc");
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    fs::read_to_string(output.with_extension("s")).expect("read assembly")
}

#[test]
fn elf_object_roundtrip_and_determinism() {
    let dir = temp_dir("elf-roundtrip");
    let assembly = emit_assembly(&dir, "run/ok/hello.tess");
    let object = asm::assemble(&assembly, ObjectFormat::Elf64).expect("assemble");
    assert!(object
        .sections
        .iter()
        .any(|section| section.name == ".text"));
    let first = object.write().expect("write elf");
    let second = object.write().expect("write elf again");
    assert_eq!(first, second, "object encoding must be deterministic");
    assert_eq!(&first[..4], &[0x7f, b'E', b'L', b'F']);

    let parsed = ObjectFile::parse(&first).expect("parse elf");
    assert_eq!(parsed.format, ObjectFormat::Elf64);
    let main = parsed
        .symbols
        .iter()
        .find(|symbol| symbol.name == "main")
        .expect("main symbol");
    assert!(main.function && main.global);
    let text = parsed
        .sections
        .iter()
        .find(|section| section.name == ".text")
        .expect(".text");
    assert!(text.relocs.iter().any(|reloc| {
        reloc.symbol == "tess_print" && reloc.kind == RelocKind::Plt32 && reloc.addend == -4
    }));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn object_links_with_self_hosted_linker_and_runs() {
    let dir = temp_dir("elf-link");
    let object_path = dir.join(format!("program.{}", ObjectFormat::host().extension()));
    let status = tessrc()
        .arg("build")
        .arg("--emit-obj")
        .arg("--no-link")
        .arg("-o")
        .arg(dir.join("program"))
        .arg(fixture("run/ok/hello.tess"))
        .output()
        .expect("run tessrc");
    assert!(
        status.status.success(),
        "{}{}",
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr)
    );
    assert!(
        String::from_utf8_lossy(&status.stdout).contains("emitted"),
        "missing emitted summary"
    );
    assert!(object_path.is_file(), "missing object file");

    let runtime = dir.join("libtessrt.a");
    let built = tessrc()
        .env(
            "TESS_RUNTIME_DIR",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("runtime"),
        )
        .arg("build-runtime")
        .arg("-o")
        .arg(&runtime)
        .output()
        .expect("build runtime");
    assert!(
        built.status.success(),
        "{}{}",
        String::from_utf8_lossy(&built.stdout),
        String::from_utf8_lossy(&built.stderr)
    );

    let binary = dir.join(if cfg!(windows) { "program.exe" } else { "program" });
    let linked = tessrc()
        .arg("link")
        .arg("-o")
        .arg(&binary)
        .arg(&object_path)
        .arg(&runtime)
        .output()
        .expect("link");
    assert!(
        linked.status.success(),
        "{}{}",
        String::from_utf8_lossy(&linked.stdout),
        String::from_utf8_lossy(&linked.stderr)
    );

    let run = Command::new(&binary).output().expect("run program");
    assert_eq!(run.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&run.stdout), "Hello, Tess!");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn coff_object_has_x64_header_unwind_tables_and_roundtrips() {
    let dir = temp_dir("coff");
    let assembly = emit_assembly(&dir, "run/ok/hello.tess");
    let object = asm::assemble(&assembly, ObjectFormat::CoffX64).expect("assemble coff");
    let first = object.write().expect("write coff");
    let second = object.write().expect("write coff again");
    assert_eq!(first, second, "COFF encoding must be deterministic");
    assert_eq!(u16::from_le_bytes([first[0], first[1]]), 0x8664);

    let parsed = ObjectFile::parse(&first).expect("parse coff");
    assert_eq!(parsed.format, ObjectFormat::CoffX64);
    for name in [".text", ".data", ".rdata", ".pdata", ".xdata"] {
        assert!(
            parsed.sections.iter().any(|section| section.name == name),
            "missing {name}"
        );
    }
    let functions = parsed
        .symbols
        .iter()
        .filter(|symbol| symbol.function && symbol.section.is_some())
        .count();
    assert!(functions > 0);
    let pdata = parsed
        .sections
        .iter()
        .find(|section| section.name == ".pdata")
        .expect(".pdata");
    assert_eq!(pdata.data.len(), functions * 12);
    assert_eq!(pdata.relocs.len(), functions * 3);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn objdump_reads_elf_and_reports_symbols_and_relocations() {
    let dir = temp_dir("objdump");
    let object_path = dir.join(format!("program.{}", ObjectFormat::host().extension()));
    let status = tessrc()
        .arg("build")
        .arg("--emit-obj")
        .arg("--no-link")
        .arg("-o")
        .arg(dir.join("program"))
        .arg(fixture("run/ok/hello.tess"))
        .output()
        .expect("run tessrc");
    assert!(status.status.success());

    let output = objdump()
        .arg(&object_path)
        .output()
        .expect("run tess-objdump");
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains(&format!("format {}", ObjectFormat::host().name())),
        "{text}"
    );
    assert!(text.contains(".text size="), "{text}");
    assert!(text.contains("global func"), "{text}");
    if ObjectFormat::host() == ObjectFormat::Elf64 {
        assert!(text.contains("R_X86_64_PLT32 tess_print -4"), "{text}");
    } else {
        assert!(text.contains("REL32 tess_print"), "{text}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn object_output_is_deterministic_across_builds() {
    let dir = temp_dir("deterministic");
    let source = dir.join("main.tess");
    fs::write(
        &source,
        "fn main() -> Unit {\n    print(\"stable\\n\");\n    return;\n}\n",
    )
    .expect("write source");
    let mut outputs = Vec::new();
    for run in 0..2 {
        let stem = dir.join(format!("run{run}"));
        let status = tessrc()
            .arg("build")
            .arg("--emit-obj")
            .arg("--no-link")
            .arg("-o")
            .arg(&stem)
            .arg(&source)
            .output()
            .expect("run tessrc");
        assert!(status.status.success());
        outputs.push(
            fs::read(stem.with_extension(ObjectFormat::host().extension()))
                .expect("read object"),
        );
    }
    assert_eq!(outputs[0], outputs[1]);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn instruction_corpus_matches_gnu_as() {
    let dir = temp_dir("oracle");
    let assembly = "\t.text\n\
\t.globl corpus\n\
corpus:\n\
\tmovq %rax, %rcx\n\
\tmovq %rcx, %rdx\n\
\tmovq %rax, (%rcx)\n\
\tmovq (%rcx), %rax\n\
\tmovq (%rsp), %rdi\n\
\tmovq %rdi, (%rax)\n\
\tmovq (%rax), %rcx\n\
\tleaq 8(%rsp), %rsi\n\
\tleaq 8(%rsi,%rdi,8), %rax\n\
\tleaq 1(%rsi,%rdx,4), %rcx\n\
\tmovq $5, %rax\n\
\tmovq $0, (%r11)\n\
\tmovabsq $0x1122334455667788, %rax\n\
\tmovl $1, %edi\n\
\tmovl %eax, %eax\n\
\tleaq -8(%rbp), %rax\n\
\tleaq 8(%rax), %rax\n\
\tmovsbq %al, %rax\n\
\tmovzbq (%rcx), %rax\n\
\tmovsbq 8(%rcx), %rax\n\
\tmovzwq (%rcx), %rax\n\
\tmovslq (%rcx), %rax\n\
\tmovzwq %ax, %rax\n\
\tmovslq %eax, %rax\n\
\tmovzbl %al, %eax\n\
\taddq %rcx, %rax\n\
\tsubq $16, %rsp\n\
\timulq %rcx, %rax\n\
\tandl $1, %eax\n\
\txorl %eax, %eax\n\
\txorl $0x80000000, %eax\n\
\tcmpq %rdx, %rcx\n\
\ttestq %rax, %rax\n\
\tsetne %al\n\
\tmovq %rax, %xmm0\n\
\tmovq %xmm0, %rax\n\
\taddsd %xmm1, %xmm0\n\
\tcvtsi2sdq %rax, %xmm0\n\
\tcvttsd2siq %xmm0, %rax\n\
\t.section .note.GNU-stack,\"\",@progbits\n";
    let asm_path = dir.join("corpus.s");
    fs::write(&asm_path, assembly).expect("write asm");

    if Command::new("as").arg("--version").output().is_err() {
        eprintln!("skipping: GNU as not available");
        return;
    }
    let gas = dir.join("gas.o");
    let status = Command::new("as")
        .arg("--64")
        .arg("-o")
        .arg(&gas)
        .arg(&asm_path)
        .status()
        .expect("run as");
    assert!(status.success());

    let ours = asm::assemble(assembly, ObjectFormat::Elf64)
        .expect("assemble")
        .write()
        .expect("write");
    let ours_path = dir.join("ours.o");
    fs::write(&ours_path, ours).expect("write ours");

    let gas_text = dir.join("gas.text");
    let ours_text = dir.join("ours.text");
    for (object, text) in [(&gas, &gas_text), (&ours_path, &ours_text)] {
        let status = Command::new("objcopy")
            .arg("-O")
            .arg("binary")
            .arg("--only-section=.text")
            .arg(object)
            .arg(text)
            .status()
            .expect("run objcopy");
        assert!(status.success());
    }
    let gas_bytes = fs::read(&gas_text).expect("gas text");
    let our_bytes = fs::read(&ours_text).expect("our text");
    assert_eq!(
        gas_bytes, our_bytes,
        "instruction encoding differs from GNU as"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn no_link_requires_an_emit_flag() {
    let status = tessrc()
        .arg("build")
        .arg("--no-link")
        .arg(fixture("run/ok/hello.tess"))
        .output()
        .expect("run tessrc");
    assert_eq!(status.status.code(), Some(2));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr)
    );
    assert!(text.contains("--emit-mir"), "{text}");
}

#[test]
fn coff_relocation_overflow_roundtrips() {
    use tessrc::obj::{Relocation, Section, SectionKind, Symbol};
    let count = 70_000usize;
    let mut object = ObjectFile::new(ObjectFormat::CoffX64);
    object.sections.push(Section {
        name: ".text".to_string(),
        kind: SectionKind::Text,
        align: 1,
        data: vec![0; 8],
        relocs: (0..count)
            .map(|index| Relocation {
                offset: ((index % 2) * 4) as u64,
                symbol: "target".to_string(),
                kind: RelocKind::Pc32,
                addend: -4,
            })
            .collect(),
    });
    object.symbols.push(Symbol {
        name: "target".to_string(),
        section: Some(0),
        value: 0,
        size: 0,
        global: true,
        function: false,
        prologue_size: 0,
        stack_size: 0,
    });
    let bytes = object.write().expect("write overflow COFF");
    assert_eq!(u16::from_le_bytes([bytes[20 + 32], bytes[20 + 33]]), 0xffff);
    let characteristics = u32::from_le_bytes([
        bytes[20 + 36],
        bytes[20 + 37],
        bytes[20 + 38],
        bytes[20 + 39],
    ]);
    assert_ne!(characteristics & 0x0100_0000, 0, "overflow flag missing");
    let parsed = ObjectFile::parse(&bytes).expect("parse overflow COFF");
    let text = parsed
        .sections
        .iter()
        .find(|section| section.name == ".text")
        .expect(".text");
    assert_eq!(text.relocs.len(), count);
    assert_eq!(text.relocs[0].symbol, "target");
    assert_eq!(text.relocs[count - 1].symbol, "target");
}
