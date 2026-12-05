//! Deterministic Unix `ar` archive writer (v0.5 M21A).
//!
//! The writer emits the System V / GNU `ar` container format with fixed
//! metadata: members are sorted by name, timestamps are zero, owner/group are
//! zero and the mode is `100644`. Two builds of the same members therefore
//! produce byte-identical archives.
//!
//! A GNU `/` symbol index is emitted so that GNU `ld` can resolve members
//! without running `ranlib`. The index is part of the deterministic output:
//! symbols are listed in member order and each member's object symbol order.
//!
//! M22J adds the COFF (Microsoft) archive subset used on Windows x64: two
//! linker members (big-endian first, little-endian second), a `//` long-name
//! table for members that do not fit the 16-byte header field, and zeroed
//! timestamps/owner fields. The reader accepts both COFF and GNU archives so
//! `tess-link` can consume either container.

use crate::obj::ObjectFile;

const GLOBAL_MAGIC: &[u8] = b"!<arch>\n";
const HEADER_LEN: usize = 60;

/// One member read back from an archive.
#[derive(Debug, Clone)]
pub struct ArchiveMember {
    pub name: String,
    pub data: Vec<u8>,
}

/// Read a System V/GNU `ar` archive into its members (v0.5 M22A).
///
/// The GNU `/` symbol index and `//` long-name table are skipped; the writer in
/// this module only emits short names, which is the subset `tess-link` needs.
pub fn read_archive(bytes: &[u8]) -> Result<Vec<ArchiveMember>, String> {
    if !bytes.starts_with(GLOBAL_MAGIC) {
        return Err("not an ar archive (missing `!<arch>` magic)".to_string());
    }
    let mut members = Vec::new();
    let mut offset = GLOBAL_MAGIC.len();
    while offset < bytes.len() {
        let header_end = offset
            .checked_add(HEADER_LEN)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| format!("truncated archive member header at {offset}"))?;
        let header = &bytes[offset..header_end];
        if &header[58..60] != b"`\n" {
            return Err(format!("invalid archive member terminator at {offset}"));
        }
        let raw_name = String::from_utf8_lossy(&header[..16]).trim().to_string();
        let size_text = String::from_utf8_lossy(&header[48..58]).trim().to_string();
        let size: usize = size_text
            .parse()
            .map_err(|_| format!("invalid archive member size `{size_text}` at {offset}"))?;
        let data_start = header_end;
        let data_end = data_start
            .checked_add(size)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| format!("truncated archive member `{raw_name}` at {offset}"))?;
        if raw_name != "/" && raw_name != "//" && !raw_name.is_empty() {
            members.push(ArchiveMember {
                name: raw_name.trim_end_matches('/').to_string(),
                data: bytes[data_start..data_end].to_vec(),
            });
        }
        offset = data_end + (size % 2);
    }
    Ok(members)
}

/// Write an archive from `(member_name, object_bytes)` pairs.
pub fn write_archive(members: &[(String, Vec<u8>)]) -> Result<Vec<u8>, String> {
    let mut sorted = members.to_vec();
    sorted.sort_by(|left, right| left.0.cmp(&right.0));

    // Collect the defined global symbols of every member. The archive index
    // stores (member header offset, symbol name) pairs.
    let mut symbols: Vec<(usize, String)> = Vec::new();
    let mut member_offsets = Vec::with_capacity(sorted.len());
    let index_size = index_data_size(&sorted)?;
    let mut offset = GLOBAL_MAGIC.len() + member_size(index_size);
    for (name, data) in &sorted {
        validate_name(name)?;
        member_offsets.push(offset);
        let object = ObjectFile::parse(data)
            .map_err(|message| format!("cannot index archive member `{name}`: {message}"))?;
        for symbol in object.symbols {
            if symbol.global && symbol.section.is_some() {
                symbols.push((offset, symbol.name));
            }
        }
        offset += member_size(data.len());
    }

    let mut out = Vec::with_capacity(offset);
    out.extend_from_slice(GLOBAL_MAGIC);
    let mut index = Vec::with_capacity(index_size);
    write_u32_be(&mut index, symbols.len() as u32);
    for (member_offset, _) in &symbols {
        write_u32_be(&mut index, *member_offset as u32);
    }
    for (_, name) in &symbols {
        index.extend_from_slice(name.as_bytes());
        index.push(0);
    }
    debug_assert_eq!(index.len(), index_size);
    write_member(&mut out, "/", &index)?;
    for (name, data) in sorted {
        write_member(&mut out, &name, &data)?;
    }
    Ok(out)
}

/// Write a deterministic COFF (Microsoft) archive from `(member_name, object_bytes)`.
///
/// Members are sorted by name, metadata is zeroed and the two standard linker
/// members are emitted with big-endian/little-endian symbol offsets. Long member
/// names are stored in a `//` table and referenced as `/offset`.
pub fn write_coff_archive(members: &[(String, Vec<u8>)]) -> Result<Vec<u8>, String> {
    let mut sorted = members.to_vec();
    sorted.sort_by(|left, right| left.0.cmp(&right.0));

    // Long-name table.
    let mut longnames: Vec<u8> = Vec::new();
    let mut header_names: Vec<String> = Vec::with_capacity(sorted.len());
    for (name, _) in &sorted {
        validate_coff_name(name)?;
        if name.len() <= 15
            && !name.contains('/')
            && !name.chars().any(|ch| ch.is_whitespace() || ch.is_control())
        {
            header_names.push(format!("{name}/"));
        } else {
            if longnames.len() % 2 == 1 {
                longnames.push(0);
            }
            let offset = longnames.len();
            longnames.extend_from_slice(name.as_bytes());
            longnames.push(0);
            header_names.push(format!("/{offset}"));
        }
    }

    // (member index, symbol name) pairs for both linker members.
    let mut symbols: Vec<(usize, String)> = Vec::new();
    for (index, (name, data)) in sorted.iter().enumerate() {
        let object = ObjectFile::parse(data)
            .map_err(|message| format!("cannot index archive member `{name}`: {message}"))?;
        for symbol in object.symbols {
            if symbol.global && symbol.section.is_some() && !symbol.name.is_empty() {
                symbols.push((index, symbol.name));
            }
        }
    }

    let mut first = Vec::new();
    write_u32_be(&mut first, symbols.len() as u32);
    first.resize(first.len() + symbols.len() * 4, 0);
    for (_, name) in &symbols {
        first.extend_from_slice(name.as_bytes());
        first.push(0);
    }

    let mut second = Vec::new();
    second.extend_from_slice(&(symbols.len() as u32).to_le_bytes());
    second.resize(second.len() + symbols.len() * 4, 0);
    for (member_index, _) in &symbols {
        second.extend_from_slice(&((*member_index as u16) + 1).to_le_bytes());
    }
    for (_, name) in &symbols {
        second.extend_from_slice(name.as_bytes());
        second.push(0);
    }

    // Member header offsets follow the magic and the two/three index members.
    let mut offset = GLOBAL_MAGIC.len() + member_size(first.len()) + member_size(second.len());
    if !longnames.is_empty() {
        offset += member_size(longnames.len());
    }
    let mut member_offsets = Vec::with_capacity(sorted.len());
    for (_, data) in &sorted {
        member_offsets.push(offset);
        offset += member_size(data.len());
    }
    for (position, (member_index, _)) in symbols.iter().enumerate() {
        let value = member_offsets[*member_index] as u32;
        first[4 + position * 4..4 + position * 4 + 4].copy_from_slice(&value.to_be_bytes());
        second[4 + position * 4..4 + position * 4 + 4].copy_from_slice(&value.to_le_bytes());
    }

    let mut out = Vec::with_capacity(offset);
    out.extend_from_slice(GLOBAL_MAGIC);
    write_named_member(&mut out, "/", &first)?;
    write_named_member(&mut out, "/", &second)?;
    if !longnames.is_empty() {
        write_named_member(&mut out, "//", &longnames)?;
    }
    for (position, (_, data)) in sorted.iter().enumerate() {
        write_named_member(&mut out, &header_names[position], data)?;
    }
    Ok(out)
}

/// Read a COFF/GNU archive, resolving `/offset` long names from the `//` table.
///
/// The two COFF linker members (both named `/`) and the optional GNU symbol
/// index are skipped; only real object members are returned.
pub fn read_coff_archive(bytes: &[u8]) -> Result<Vec<ArchiveMember>, String> {
    if !bytes.starts_with(GLOBAL_MAGIC) {
        return Err("not an ar archive (missing `!<arch>` magic)".to_string());
    }
    let mut raw_members: Vec<(String, Vec<u8>)> = Vec::new();
    let mut longnames: Option<Vec<u8>> = None;
    let mut offset = GLOBAL_MAGIC.len();
    while offset < bytes.len() {
        let header_end = offset
            .checked_add(HEADER_LEN)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| format!("truncated archive member header at {offset}"))?;
        let header = &bytes[offset..header_end];
        if &header[58..60] != b"`\n" {
            return Err(format!("invalid archive member terminator at {offset}"));
        }
        let raw_name = String::from_utf8_lossy(&header[..16]).trim().to_string();
        let size_text = String::from_utf8_lossy(&header[48..58]).trim().to_string();
        let size: usize = size_text
            .parse()
            .map_err(|_| format!("invalid archive member size `{size_text}` at {offset}"))?;
        let data_start = header_end;
        let data_end = data_start
            .checked_add(size)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| format!("truncated archive member `{raw_name}` at {offset}"))?;
        let data = bytes[data_start..data_end].to_vec();
        if raw_name == "//" {
            longnames = Some(data);
        } else if raw_name != "/" && !raw_name.is_empty() {
            raw_members.push((raw_name, data));
        }
        offset = data_end + (size % 2);
    }

    let mut members = Vec::with_capacity(raw_members.len());
    for (raw_name, data) in raw_members {
        let name = if let Some(offset) = raw_name.strip_prefix('/') {
            let offset: usize = offset
                .parse()
                .map_err(|_| format!("invalid archive long-name reference `{raw_name}`"))?;
            let table = longnames
                .as_ref()
                .ok_or_else(|| "archive references `//` but has no long-name table".to_string())?;
            if offset >= table.len() {
                return Err(format!("archive long-name offset {offset} is out of range"));
            }
            cstr_at_local(table, offset)
        } else {
            raw_name.trim_end_matches('/').to_string()
        };
        if name.is_empty() {
            continue;
        }
        members.push(ArchiveMember { name, data });
    }
    Ok(members)
}

fn validate_coff_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("archive member name is empty".to_string());
    }
    if name.chars().any(char::is_control) {
        return Err(format!(
            "archive member name `{name}` contains a control character"
        ));
    }
    Ok(())
}

fn write_named_member(out: &mut Vec<u8>, name: &str, data: &[u8]) -> Result<(), String> {
    if name.len() > 16 {
        return Err(format!("archive member header name `{name}` is too long"));
    }
    let field = |text: String, width: usize| -> Vec<u8> {
        let mut bytes = text.into_bytes();
        bytes.resize(width, b' ');
        bytes
    };
    let mut header = Vec::with_capacity(HEADER_LEN);
    header.extend(field(name.to_string(), 16));
    header.extend(field("0".to_string(), 12)); // mtime
    header.extend(field("0".to_string(), 6)); // uid
    header.extend(field("0".to_string(), 6)); // gid
    header.extend(field("0".to_string(), 8)); // mode
    header.extend(field(data.len().to_string(), 10)); // size
    header.extend_from_slice(b"`\n");
    debug_assert_eq!(header.len(), HEADER_LEN);

    out.extend_from_slice(&header);
    out.extend_from_slice(data);
    if data.len() % 2 == 1 {
        out.push(b'\n');
    }
    Ok(())
}

fn cstr_at_local(bytes: &[u8], offset: usize) -> String {
    let end = bytes[offset..]
        .iter()
        .position(|byte| *byte == 0)
        .map(|length| offset + length)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[offset..end]).into_owned()
}

fn index_data_size(members: &[(String, Vec<u8>)]) -> Result<usize, String> {
    let mut symbols = 0usize;
    let mut names = 0usize;
    for (name, data) in members {
        validate_name(name)?;
        let object = ObjectFile::parse(data)
            .map_err(|message| format!("cannot index archive member `{name}`: {message}"))?;
        for symbol in object.symbols {
            if symbol.global && symbol.section.is_some() {
                symbols += 1;
                names += symbol.name.len() + 1;
            }
        }
    }
    Ok(4 + 4 * symbols + names)
}

/// Header, data and optional alignment pad byte for one member.
fn member_size(data_len: usize) -> usize {
    HEADER_LEN + data_len + data_len % 2
}

fn validate_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("archive member name is empty".to_string());
    }
    if name.len() > 15 {
        return Err(format!(
            "archive member name `{name}` is longer than 15 bytes"
        ));
    }
    if name.contains('/') || name.chars().any(char::is_whitespace) {
        return Err(format!(
            "archive member name `{name}` contains an invalid character"
        ));
    }
    Ok(())
}

fn write_member(out: &mut Vec<u8>, name: &str, data: &[u8]) -> Result<(), String> {
    if name != "/" {
        validate_name(name)?;
    }

    let field = |text: String, width: usize| -> Vec<u8> {
        let mut bytes = text.into_bytes();
        bytes.resize(width, b' ');
        bytes
    };
    let header_name = if name == "/" {
        "/".to_string()
    } else {
        format!("{name}/")
    };
    let mut header = Vec::with_capacity(HEADER_LEN);
    header.extend(field(header_name, 16));
    header.extend(field("0".to_string(), 12)); // mtime
    header.extend(field("0".to_string(), 6)); // uid
    header.extend(field("0".to_string(), 6)); // gid
    header.extend(field("100644".to_string(), 8)); // mode
    header.extend(field(data.len().to_string(), 10)); // size
    header.extend_from_slice(b"`\n");
    debug_assert_eq!(header.len(), HEADER_LEN);

    out.extend_from_slice(&header);
    out.extend_from_slice(data);
    if data.len() % 2 == 1 {
        out.push(b'\n');
    }
    Ok(())
}

fn write_u32_be(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asm;
    use crate::obj::ObjectFormat;

    fn object_bytes(symbol: &str) -> Vec<u8> {
        let source =
            format!(".text\n.globl {symbol}\n.type {symbol}, @function\n{symbol}:\n\tret\n");
        asm::assemble(&source, ObjectFormat::Elf64)
            .expect("assemble test member")
            .write()
            .expect("object bytes")
    }

    fn read_members(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
        assert!(bytes.starts_with(GLOBAL_MAGIC));
        let mut offset = GLOBAL_MAGIC.len();
        let mut members = Vec::new();
        while offset < bytes.len() {
            let header = &bytes[offset..offset + HEADER_LEN];
            let raw = String::from_utf8_lossy(&header[..16]).trim().to_string();
            let name = if raw == "/" {
                raw
            } else {
                raw.trim_end_matches('/').to_string()
            };
            let size: usize = String::from_utf8_lossy(&header[48..58])
                .trim()
                .parse()
                .expect("member size");
            let data = bytes[offset + HEADER_LEN..offset + HEADER_LEN + size].to_vec();
            members.push((name, data));
            offset += HEADER_LEN + size + (size % 2);
        }
        members
    }

    #[test]
    fn writes_sorted_deterministic_members() {
        let members = vec![
            ("shim.o".to_string(), object_bytes("shim_symbol")),
            ("mem.o".to_string(), object_bytes("mem_symbol")),
        ];
        let first = write_archive(&members).expect("archive");
        let second = write_archive(&members).expect("archive");
        assert_eq!(first, second);

        let parsed = read_members(&first);
        // The first member is the GNU symbol index.
        assert_eq!(parsed[0].0, "/");
        assert_eq!(parsed[1].0, "mem.o");
        assert_eq!(parsed[2].0, "shim.o");

        // The index lists both exported symbols with big-endian offsets.
        let index = &parsed[0].1;
        let count = u32::from_be_bytes(index[0..4].try_into().unwrap()) as usize;
        assert_eq!(count, 2);
        let names = &index[4 + 4 * count..];
        assert!(names.windows(11).any(|window| window == b"mem_symbol\0"));

        // Fixed metadata: mtime/uid/gid are zero and mode is 100644.
        let header = &first[GLOBAL_MAGIC.len()..GLOBAL_MAGIC.len() + HEADER_LEN];
        assert_eq!(&header[16..28], b"0           ");
        assert_eq!(&header[28..34], b"0     ");
        assert_eq!(&header[34..40], b"0     ");
        assert_eq!(&header[40..48], b"100644  ");
    }

    #[test]
    fn reads_back_members_and_skips_index() {
        let members = vec![
            ("shim.o".to_string(), object_bytes("shim_symbol")),
            ("mem.o".to_string(), object_bytes("mem_symbol")),
        ];
        let bytes = write_archive(&members).expect("archive");
        let parsed = read_archive(&bytes).expect("read archive");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "mem.o");
        assert_eq!(parsed[1].name, "shim.o");
        assert_eq!(parsed[0].data, members[1].1);
        assert_eq!(parsed[1].data, members[0].1);
    }

    #[test]
    fn rejects_non_archive_input() {
        assert!(read_archive(b"not an archive").is_err());
    }

    #[test]
    fn rejects_long_names() {
        assert!(write_archive(&[("a-very-long-name.o".to_string(), vec![])]).is_err());
    }
}
