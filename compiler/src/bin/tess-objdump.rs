//! `tess-objdump` — read ELF64/COFF x64 objects without binutils (v0.5 M20).

use std::process::ExitCode;

use tessrc::obj::{ObjectFile, ObjectFormat, RelocKind};

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!("usage: tess-objdump <object-file>");
        return ExitCode::from(2);
    };
    if args.next().is_some() {
        eprintln!("usage: tess-objdump <object-file>");
        return ExitCode::from(2);
    }
    match dump(&path) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("tess-objdump: error: {message}");
            ExitCode::from(2)
        }
    }
}

fn dump(path: &str) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|error| format!("cannot read {path}: {error}"))?;
    let object = ObjectFile::parse(&bytes)?;
    println!("file {path}");
    println!("format {}", object.format.name());

    println!("sections:");
    for index in object.ordered_sections() {
        let section = &object.sections[index];
        println!(
            "  {} size={} align={}",
            section.name,
            section.data.len(),
            section.align
        );
    }

    println!("symbols:");
    for index in object.ordered_symbols() {
        let symbol = &object.symbols[index];
        let binding = if symbol.global { "global" } else { "local" };
        let kind = if symbol.function {
            "func"
        } else if symbol.section.is_some() {
            "object"
        } else {
            "undef"
        };
        let section = symbol
            .section
            .map(|section| object.sections[section].name.as_str())
            .unwrap_or("UND");
        println!(
            "  {binding} {kind} 0x{:x} {} {}",
            symbol.value, section, symbol.name
        );
    }

    println!("relocations:");
    for index in object.ordered_sections() {
        let section = &object.sections[index];
        for reloc in &section.relocs {
            println!(
                "  {}+0x{:x} {} {} {:+}",
                section.name,
                reloc.offset,
                reloc_name(object.format, reloc.kind),
                reloc.symbol,
                reloc.addend
            );
        }
    }
    Ok(())
}

fn reloc_name(format: ObjectFormat, kind: RelocKind) -> &'static str {
    match (format, kind) {
        (ObjectFormat::Elf64, RelocKind::Pc32) => "R_X86_64_PC32",
        (ObjectFormat::Elf64, RelocKind::Plt32) => "R_X86_64_PLT32",
        (ObjectFormat::Elf64, RelocKind::Abs64) => "R_X86_64_64",
        (ObjectFormat::Elf64, RelocKind::Abs32) => "R_X86_64_32",
        (ObjectFormat::Elf64, RelocKind::Abs32Nb) => "R_X86_64_32",
        (ObjectFormat::Elf64, RelocKind::SecRel) => "R_X86_64_32S",
        (ObjectFormat::CoffX64, RelocKind::Pc32 | RelocKind::Plt32) => "REL32",
        (ObjectFormat::CoffX64, RelocKind::Abs64) => "ADDR64",
        (ObjectFormat::CoffX64, RelocKind::Abs32) => "ADDR32",
        (ObjectFormat::CoffX64, RelocKind::Abs32Nb) => "ADDR32NB",
        (ObjectFormat::CoffX64, RelocKind::SecRel) => "SECREL",
    }
}
