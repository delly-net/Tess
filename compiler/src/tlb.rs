//! `.tlb` (Tess Library) container (v0.6.6).
//!
//! A plugin build no longer writes a `.dll`/`.so` directly: the plugin is
//! compiled to `.mb` (the binary compressed MIR container, see
//! [`crate::mir::binary`]) and every related file is packed into a single
//! `.tlb` zip archive:
//!
//! ```text
//! tlb.json               metadata (schema, alias, target, entry, hash, files, references)
//! <alias>.tessabi.json   plugin contract
//! <alias>.h              generated C header
//! plugin.mb              compiled plugin MIR (cdylib wrappers included)
//! src/<relative>.tess    entry `.tess` plus every source file from its module graph
//! ```
//!
//! The archive is deterministic: entries are sorted by name, stored without
//! compression (method 0) and carry a fixed DOS timestamp (1980-01-01 00:00),
//! so two identical builds produce byte-identical `.tlb` files. Dependencies
//! on other `.tlb` libraries are recorded as reference information
//! (`references` in `tlb.json`) instead of embedding their contents.
//!
//! The zip writer/reader is intentionally minimal and dependency-free; the
//! self-hosted mirror lives in `compiler-tess/src/107_tlb.tess`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Schema identifier written to `tlb.json`.
pub const TLB_SCHEMA: &str = "tess-tlb/1";
/// Metadata entry name.
pub const TLB_META: &str = "tlb.json";
/// Compiled plugin MIR entry name.
pub const TLB_MB: &str = "plugin.mb";
/// Prefix of packaged source files.
pub const TLB_SRC_PREFIX: &str = "src/";
/// Prefix of embedded dependent-plugin entries (v0.6.11).
pub const TLB_DEPS_PREFIX: &str = "deps/";
/// Extra bridge assembly (dynamic dependency helpers + `.rodata`, v0.6.11).
pub const TLB_BRIDGE: &str = "bridge.s";

const ZIP_LOCAL_SIG: u32 = 0x0403_4b50;
const ZIP_CENTRAL_SIG: u32 = 0x0201_4b50;
const ZIP_EOCD_SIG: u32 = 0x0605_4b50;
const ZIP_FLAG_UTF8: u16 = 0x0800;
/// Fixed DOS date: 1980-01-01 (deterministic).
const ZIP_DOS_DATE: u16 = 0x0021;
const ZIP_DOS_TIME: u16 = 0x0000;

/// Reference to another `.tlb` dependency (reference information only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlbReference {
    pub alias: String,
    pub path: String,
    pub hash: String,
}

/// Embedded dependency plugin description (v0.6.11).
///
/// `export` is `static` (sources merged under `src/deps/<alias>/`, entry in
/// `entry`) or `dynamic` (compiled MIR copied to `deps/<alias>/plugin.mb`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlbDep {
    pub alias: String,
    pub export: String,
    pub hash: String,
    pub entry: String,
}

/// Parsed `tlb.json` metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlbMeta {
    pub alias: String,
    pub target: String,
    pub entry: String,
    pub abi_version: i64,
    pub hash: String,
    pub files: Vec<String>,
    pub references: Vec<TlbReference>,
    pub deps: Vec<TlbDep>,
}

/// An unpacked `.tlb` archive.
#[derive(Debug, Clone)]
pub struct TlbArchive {
    pub meta: TlbMeta,
    pub entries: BTreeMap<String, Vec<u8>>,
}

impl TlbArchive {
    pub fn entry(&self, name: &str) -> Option<&[u8]> {
        self.entries.get(name).map(|bytes| bytes.as_slice())
    }
}

/// IEEE CRC-32 (reflected, polynomial 0xEDB88320), mirrored in `107_tlb.tess`.
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &byte in bytes {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// True when an archive entry name is a safe relative path.
fn safe_entry_name(name: &str) -> bool {
    if name.is_empty() || name.starts_with('/') || name.ends_with('/') {
        return false;
    }
    if name.contains('\\') || name.contains('\0') {
        return false;
    }
    !name.split('/').any(|part| part.is_empty() || part == "." || part == "..")
}

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn read_u16(bytes: &[u8], at: usize) -> Option<u16> {
    if at + 2 > bytes.len() {
        return None;
    }
    Some(u16::from_le_bytes([bytes[at], bytes[at + 1]]))
}

fn read_u32(bytes: &[u8], at: usize) -> Option<u32> {
    if at + 4 > bytes.len() {
        return None;
    }
    Some(u32::from_le_bytes([
        bytes[at],
        bytes[at + 1],
        bytes[at + 2],
        bytes[at + 3],
    ]))
}

/// Write a deterministic STORE zip archive. Entries are sorted by name.
pub fn zip_store(entries: &[(String, Vec<u8>)]) -> Result<Vec<u8>, String> {
    let mut sorted: Vec<&(String, Vec<u8>)> = entries.iter().collect();
    sorted.sort_by(|left, right| left.0.cmp(&right.0));
    for (index, entry) in sorted.iter().enumerate() {
        if !safe_entry_name(&entry.0) {
            return Err(format!("unsafe zip entry name `{}`", entry.0));
        }
        if index > 0 && sorted[index - 1].0 == entry.0 {
            return Err(format!("duplicate zip entry `{}`", entry.0));
        }
    }
    let count = u16::try_from(sorted.len()).map_err(|_| "too many zip entries".to_string())?;
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    for (name, data) in &sorted {
        let crc = crc32(data);
        let size = u32::try_from(data.len()).map_err(|_| "zip entry too large".to_string())?;
        let offset = u32::try_from(out.len()).map_err(|_| "zip archive too large".to_string())?;
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len()).map_err(|_| "zip name too long".to_string())?;
        // Local file header.
        push_u32(&mut out, ZIP_LOCAL_SIG);
        push_u16(&mut out, 20);
        push_u16(&mut out, ZIP_FLAG_UTF8);
        push_u16(&mut out, 0);
        push_u16(&mut out, ZIP_DOS_TIME);
        push_u16(&mut out, ZIP_DOS_DATE);
        push_u32(&mut out, crc);
        push_u32(&mut out, size);
        push_u32(&mut out, size);
        push_u16(&mut out, name_len);
        push_u16(&mut out, 0);
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central directory header.
        push_u32(&mut central, ZIP_CENTRAL_SIG);
        push_u16(&mut central, 20);
        push_u16(&mut central, 20);
        push_u16(&mut central, ZIP_FLAG_UTF8);
        push_u16(&mut central, 0);
        push_u16(&mut central, ZIP_DOS_TIME);
        push_u16(&mut central, ZIP_DOS_DATE);
        push_u32(&mut central, crc);
        push_u32(&mut central, size);
        push_u32(&mut central, size);
        push_u16(&mut central, name_len);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u32(&mut central, 0);
        push_u32(&mut central, offset);
        central.extend_from_slice(name_bytes);
    }
    let central_offset = u32::try_from(out.len()).map_err(|_| "zip archive too large".to_string())?;
    let central_size =
        u32::try_from(central.len()).map_err(|_| "zip central directory too large".to_string())?;
    out.extend_from_slice(&central);
    push_u32(&mut out, ZIP_EOCD_SIG);
    push_u16(&mut out, 0);
    push_u16(&mut out, 0);
    push_u16(&mut out, count);
    push_u16(&mut out, count);
    push_u32(&mut out, central_size);
    push_u32(&mut out, central_offset);
    push_u16(&mut out, 0);
    Ok(out)
}

/// Read a STORE zip archive, validating signatures, CRC-32, sizes and entry
/// names. Any anomaly fails closed with a descriptive message.
pub fn zip_read(bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>, String> {
    if bytes.len() < 22 {
        return Err("zip archive too short".to_string());
    }
    let search_start = bytes.len().saturating_sub(22 + 65535);
    let mut eocd: Option<usize> = None;
    let mut at = bytes.len() - 22;
    loop {
        if read_u32(bytes, at) == Some(ZIP_EOCD_SIG) {
            eocd = Some(at);
            break;
        }
        if at == search_start {
            break;
        }
        at -= 1;
    }
    let Some(eocd) = eocd else {
        return Err("zip end-of-central-directory record not found".to_string());
    };
    let disk = read_u16(bytes, eocd + 4).unwrap_or(1);
    let cd_disk = read_u16(bytes, eocd + 6).unwrap_or(1);
    let entries_disk = read_u16(bytes, eocd + 8).unwrap_or(0);
    let entries_total = read_u16(bytes, eocd + 10).unwrap_or(0);
    let cd_size = read_u32(bytes, eocd + 12).unwrap_or(0) as usize;
    let cd_offset = read_u32(bytes, eocd + 16).unwrap_or(0) as usize;
    let comment_len = read_u16(bytes, eocd + 20).unwrap_or(0) as usize;
    if disk != 0 || cd_disk != 0 || entries_disk != entries_total {
        return Err("multi-disk zip archives are not supported".to_string());
    }
    if eocd + 22 + comment_len != bytes.len() {
        return Err("zip archive has trailing bytes after its directory".to_string());
    }
    let cd_end = cd_offset
        .checked_add(cd_size)
        .ok_or_else(|| "zip central directory out of range".to_string())?;
    if cd_end > bytes.len() {
        return Err("zip central directory out of range".to_string());
    }
    let mut entries: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut cursor = cd_offset;
    for _ in 0..entries_total {
        if read_u32(bytes, cursor) != Some(ZIP_CENTRAL_SIG) {
            return Err("invalid zip central directory entry".to_string());
        }
        let flags = read_u16(bytes, cursor + 8).unwrap_or(0);
        let method = read_u16(bytes, cursor + 10).unwrap_or(1);
        let crc = read_u32(bytes, cursor + 16).unwrap_or(0);
        let compressed = read_u32(bytes, cursor + 20).unwrap_or(0) as usize;
        let uncompressed = read_u32(bytes, cursor + 24).unwrap_or(0) as usize;
        let name_len = read_u16(bytes, cursor + 28).unwrap_or(0) as usize;
        let extra_len = read_u16(bytes, cursor + 30).unwrap_or(0) as usize;
        let comment_len = read_u16(bytes, cursor + 32).unwrap_or(0) as usize;
        if cursor + 46 + name_len + extra_len + comment_len > cd_end {
            return Err("zip central directory entry truncated".to_string());
        }
        let name_bytes = &bytes[cursor + 46..cursor + 46 + name_len];
        let name = std::str::from_utf8(name_bytes)
            .map_err(|_| "zip entry name is not valid UTF-8".to_string())?
            .to_string();
        if flags & ZIP_FLAG_UTF8 == 0 {
            // Names are ASCII-only in practice; accept unflagged ASCII names.
            if !name.is_ascii() {
                return Err("zip entry name is not UTF-8 flagged".to_string());
            }
        }
        if !safe_entry_name(&name) {
            return Err(format!("unsafe zip entry name `{name}`"));
        }
        if method != 0 {
            return Err(format!("zip entry `{name}` uses unsupported compression method {method}"));
        }
        if compressed != uncompressed {
            return Err(format!("zip entry `{name}` has mismatched sizes"));
        }
        let local_offset = read_u32(bytes, cursor + 42).unwrap_or(0) as usize;
        if read_u32(bytes, local_offset) != Some(ZIP_LOCAL_SIG) {
            return Err(format!("zip entry `{name}` has an invalid local header"));
        }
        let local_name_len = read_u16(bytes, local_offset + 26).unwrap_or(0) as usize;
        let local_extra_len = read_u16(bytes, local_offset + 28).unwrap_or(0) as usize;
        let data_start = local_offset
            .checked_add(30)
            .and_then(|value| value.checked_add(local_name_len))
            .and_then(|value| value.checked_add(local_extra_len))
            .ok_or_else(|| format!("zip entry `{name}` has an invalid local header"))?;
        if local_name_len != name_len || &bytes[local_offset + 30..local_offset + 30 + local_name_len] != name_bytes {
            return Err(format!("zip entry `{name}` local name mismatch"));
        }
        let data_end = data_start
            .checked_add(compressed)
            .ok_or_else(|| format!("zip entry `{name}` out of range"))?;
        if data_end > bytes.len() {
            return Err(format!("zip entry `{name}` data out of range"));
        }
        let data = &bytes[data_start..data_end];
        let actual = crc32(data);
        if actual != crc {
            return Err(format!(
                "zip entry `{name}` CRC mismatch (expected {crc:08x}, got {actual:08x})"
            ));
        }
        if entries.insert(name.clone(), data.to_vec()).is_some() {
            return Err(format!("duplicate zip entry `{name}`"));
        }
        cursor += 46 + name_len + extra_len + comment_len;
    }
    if cursor != cd_end {
        return Err("zip central directory size mismatch".to_string());
    }
    Ok(entries)
}

/// Build the `tlb.json` metadata document (deterministic key order).
pub fn meta_json(meta: &TlbMeta) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str(&format!("  \"schema\": {},\n", crate::json::quoted(TLB_SCHEMA)));
    out.push_str(&format!("  \"alias\": {},\n", crate::json::quoted(&meta.alias)));
    out.push_str(&format!("  \"target\": {},\n", crate::json::quoted(&meta.target)));
    out.push_str(&format!("  \"entry\": {},\n", crate::json::quoted(&meta.entry)));
    out.push_str(&format!("  \"abiVersion\": {},\n", meta.abi_version));
    out.push_str(&format!("  \"hash\": {},\n", crate::json::quoted(&meta.hash)));
    let files: Vec<String> = meta.files.iter().map(|name| crate::json::quoted(name)).collect();
    out.push_str(&format!("  \"files\": [{}],\n", files.join(", ")));
    let mut refs: Vec<String> = Vec::new();
    for reference in &meta.references {
        refs.push(format!(
            "{{\"alias\": {}, \"path\": {}, \"hash\": {}}}",
            crate::json::quoted(&reference.alias),
            crate::json::quoted(&reference.path),
            crate::json::quoted(&reference.hash)
        ));
    }
    out.push_str(&format!("  \"references\": [{}],\n", refs.join(", ")));
    let mut deps: Vec<String> = Vec::new();
    for dep in &meta.deps {
        deps.push(format!(
            "{{\"alias\": {}, \"export\": {}, \"hash\": {}, \"entry\": {}}}",
            crate::json::quoted(&dep.alias),
            crate::json::quoted(&dep.export),
            crate::json::quoted(&dep.hash),
            crate::json::quoted(&dep.entry)
        ));
    }
    out.push_str(&format!("  \"deps\": [{}]\n", deps.join(", ")));
    out.push('}');
    out.push('\n');
    out
}

// ---------------------------------------------------------------------------
// Minimal JSON reader for `tlb.json`
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum JsonValue {
    Null,
    Bool,
    Number(i64),
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    fn get(&self, key: &str) -> Option<&JsonValue> {
        match self {
            JsonValue::Object(items) => items.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            JsonValue::String(value) => Some(value),
            _ => None,
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self {
            JsonValue::Number(value) => Some(*value),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            JsonValue::Array(items) => Some(items),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r')
        {
            self.pos += 1;
        }
    }

    fn parse_value(&mut self) -> Result<JsonValue, String> {
        self.skip_ws();
        let Some(&byte) = self.bytes.get(self.pos) else {
            return Err("unexpected end of JSON".to_string());
        };
        match byte {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => Ok(JsonValue::String(self.parse_string()?)),
            b't' => self.parse_literal("true", JsonValue::Bool),
            b'f' => self.parse_literal("false", JsonValue::Bool),
            b'n' => self.parse_literal("null", JsonValue::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            other => Err(format!("unexpected JSON byte `{}`", other as char)),
        }
    }

    fn parse_literal(&mut self, text: &str, value: JsonValue) -> Result<JsonValue, String> {
        if self.bytes[self.pos..].starts_with(text.as_bytes()) {
            self.pos += text.len();
            Ok(value)
        } else {
            Err(format!("invalid JSON literal (expected `{text}`)"))
        }
    }

    fn parse_number(&mut self) -> Result<JsonValue, String> {
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid JSON number".to_string())?;
        let value = text
            .parse::<i64>()
            .map_err(|_| format!("invalid JSON number `{text}`"))?;
        Ok(JsonValue::Number(value))
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err("expected JSON string".to_string());
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            self.pos += 1;
            match byte {
                b'"' => return Ok(out),
                b'\\' => {
                    let Some(&escaped) = self.bytes.get(self.pos) else {
                        return Err("unterminated JSON escape".to_string());
                    };
                    self.pos += 1;
                    match escaped {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{08}'),
                        b'f' => out.push('\u{0c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            if self.pos + 4 > self.bytes.len() {
                                return Err("truncated JSON unicode escape".to_string());
                            }
                            let hex = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
                                .map_err(|_| "invalid JSON unicode escape".to_string())?;
                            let code = u32::from_str_radix(hex, 16)
                                .map_err(|_| "invalid JSON unicode escape".to_string())?;
                            self.pos += 4;
                            let ch = char::from_u32(code)
                                .ok_or_else(|| "invalid JSON unicode scalar".to_string())?;
                            out.push(ch);
                        }
                        other => return Err(format!("unknown JSON escape `\\{}`", other as char)),
                    }
                }
                other => {
                    if other < 0x80 {
                        out.push(other as char);
                    } else {
                        // Re-decode the complete UTF-8 sequence starting at this byte.
                        let start = self.pos - 1;
                        let width = match other {
                            0xc0..=0xdf => 2,
                            0xe0..=0xef => 3,
                            0xf0..=0xf7 => 4,
                            _ => return Err("invalid UTF-8 in JSON string".to_string()),
                        };
                        if start + width > self.bytes.len() {
                            return Err("truncated UTF-8 in JSON string".to_string());
                        }
                        let text = std::str::from_utf8(&self.bytes[start..start + width])
                            .map_err(|_| "invalid UTF-8 in JSON string".to_string())?;
                        out.push_str(text);
                        self.pos = start + width;
                    }
                }
            }
        }
        Err("unterminated JSON string".to_string())
    }

    fn parse_array(&mut self) -> Result<JsonValue, String> {
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(&b',') => self.pos += 1,
                Some(&b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err("expected `,` or `]` in JSON array".to_string()),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonValue, String> {
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(items));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b':') {
                return Err("expected `:` in JSON object".to_string());
            }
            self.pos += 1;
            let value = self.parse_value()?;
            items.push((key, value));
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(&b',') => self.pos += 1,
                Some(&b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(items));
                }
                _ => return Err("expected `,` or `}` in JSON object".to_string()),
            }
        }
    }
}

fn parse_json(text: &str) -> Result<JsonValue, String> {
    let mut parser = JsonParser {
        bytes: text.as_bytes(),
        pos: 0,
    };
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err("trailing characters after JSON document".to_string());
    }
    Ok(value)
}

/// Parse `tlb.json` metadata, validating schema and required fields.
pub fn parse_meta(text: &str) -> Result<TlbMeta, String> {
    let value = parse_json(text)?;
    let schema = value
        .get("schema")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "tlb.json is missing `schema`".to_string())?;
    if schema != TLB_SCHEMA {
        return Err(format!("unsupported tlb schema `{schema}`"));
    }
    let alias = value
        .get("alias")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "tlb.json is missing `alias`".to_string())?
        .to_string();
    let target = value
        .get("target")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "tlb.json is missing `target`".to_string())?
        .to_string();
    let entry = value
        .get("entry")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "tlb.json is missing `entry`".to_string())?
        .to_string();
    if !entry.starts_with(TLB_SRC_PREFIX) || !safe_entry_name(&entry) || !entry.ends_with(".tess") {
        return Err(format!("tlb.json has an invalid entry `{entry}`"));
    }
    let abi_version = value
        .get("abiVersion")
        .and_then(JsonValue::as_i64)
        .ok_or_else(|| "tlb.json is missing `abiVersion`".to_string())?;
    let hash = value
        .get("hash")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "tlb.json is missing `hash`".to_string())?
        .to_string();
    let mut files = Vec::new();
    for item in value
        .get("files")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| "tlb.json is missing `files`".to_string())?
    {
        let name = item
            .as_str()
            .ok_or_else(|| "tlb.json `files` must contain strings".to_string())?;
        if !safe_entry_name(name) {
            return Err(format!("tlb.json has an unsafe file name `{name}`"));
        }
        files.push(name.to_string());
    }
    let mut references = Vec::new();
    if let Some(items) = value.get("references").and_then(JsonValue::as_array) {
        for item in items {
            let alias = item
                .get("alias")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| "tlb.json reference is missing `alias`".to_string())?
                .to_string();
            let path = item
                .get("path")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| "tlb.json reference is missing `path`".to_string())?
                .to_string();
            let hash = item
                .get("hash")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| "tlb.json reference is missing `hash`".to_string())?
                .to_string();
            references.push(TlbReference { alias, path, hash });
        }
    }
    let mut deps = Vec::new();
    if let Some(items) = value.get("deps").and_then(JsonValue::as_array) {
        for item in items {
            let alias = item
                .get("alias")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| "tlb.json dep is missing `alias`".to_string())?
                .to_string();
            let export = item
                .get("export")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| "tlb.json dep is missing `export`".to_string())?
                .to_string();
            if export != "static" && export != "dynamic" {
                return Err(format!("tlb.json dep `{alias}` has unsupported export `{export}`"));
            }
            let hash = item
                .get("hash")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| "tlb.json dep is missing `hash`".to_string())?
                .to_string();
            let entry = item
                .get("entry")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string();
            if !entry.is_empty()
                && (!entry.starts_with(TLB_SRC_PREFIX) || !safe_entry_name(&entry))
            {
                return Err(format!("tlb.json dep `{alias}` has an unsafe entry `{entry}`"));
            }
            deps.push(TlbDep {
                alias,
                export,
                hash,
                entry,
            });
        }
    }
    Ok(TlbMeta {
        alias,
        target,
        entry,
        abi_version,
        hash,
        files,
        references,
        deps,
    })
}

/// Pack a `.tlb` archive from the compiled plugin artifacts.
///
/// `sources` maps paths relative to the entry file's directory (for example
/// `math.tess` or `sub/util.tess`) to their text. They are stored under
/// `src/`.
pub fn pack_tlb(
    alias: &str,
    target: &str,
    entry_rel: &str,
    abi_version: i64,
    hash: &str,
    abi_json: &[u8],
    header: &[u8],
    mb: &[u8],
    sources: &[(String, String)],
    references: &[TlbReference],
) -> Result<Vec<u8>, String> {
    pack_tlb_deps(
        alias,
        target,
        entry_rel,
        abi_version,
        hash,
        abi_json,
        header,
        mb,
        sources,
        references,
        &[],
        &[],
    )
}

/// Pack a `.tlb` archive including embedded dependent plugin entries
/// (`extra_entries`: `deps/...`, `bridge.s`) and `deps` metadata (v0.6.11).
#[allow(clippy::too_many_arguments)]
pub fn pack_tlb_deps(
    alias: &str,
    target: &str,
    entry_rel: &str,
    abi_version: i64,
    hash: &str,
    abi_json: &[u8],
    header: &[u8],
    mb: &[u8],
    sources: &[(String, String)],
    references: &[TlbReference],
    deps: &[TlbDep],
    extra_entries: &[(String, Vec<u8>)],
) -> Result<Vec<u8>, String> {
    if entry_rel.is_empty() || entry_rel.starts_with('/') || entry_rel.contains("..") {
        return Err(format!("invalid tlb entry `{entry_rel}`"));
    }
    let entry_entry = format!("{TLB_SRC_PREFIX}{entry_rel}");
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    entries.push((entry_entry.clone(), sources_entry(sources, entry_rel)?));
    entries.push((format!("{alias}.tessabi.json"), abi_json.to_vec()));
    entries.push((format!("{alias}.h"), header.to_vec()));
    entries.push((TLB_MB.to_string(), mb.to_vec()));
    for (rel, text) in sources {
        if rel == entry_rel {
            continue;
        }
        if rel.is_empty() || rel.starts_with('/') || rel.contains('\\') {
            return Err(format!("unsafe source path `{rel}`"));
        }
        if rel.split('/').any(|part| part.is_empty() || part == "." || part == "..") {
            return Err(format!("unsafe source path `{rel}`"));
        }
        entries.push((format!("{TLB_SRC_PREFIX}{rel}"), text.as_bytes().to_vec()));
    }
    for (name, data) in extra_entries {
        if !safe_entry_name(name) {
            return Err(format!("unsafe tlb entry `{name}`"));
        }
        if entries.iter().any(|(existing, _)| existing == name) {
            return Err(format!("duplicate tlb entry `{name}`"));
        }
        entries.push((name.clone(), data.clone()));
    }
    let mut files: Vec<String> = entries.iter().map(|(name, _)| name.clone()).collect();
    files.push(TLB_META.to_string());
    files.sort();
    let mut deps_sorted = deps.to_vec();
    deps_sorted.sort_by(|left, right| left.alias.cmp(&right.alias));
    let meta = TlbMeta {
        alias: alias.to_string(),
        target: target.to_string(),
        entry: entry_entry,
        abi_version,
        hash: hash.to_string(),
        files,
        references: references.to_vec(),
        deps: deps_sorted,
    };
    entries.push((TLB_META.to_string(), meta_json(&meta).into_bytes()));
    zip_store(&entries)
}

fn sources_entry(sources: &[(String, String)], entry_rel: &str) -> Result<Vec<u8>, String> {
    sources
        .iter()
        .find(|(rel, _)| rel == entry_rel)
        .map(|(_, text)| text.as_bytes().to_vec())
        .ok_or_else(|| format!("tlb source set is missing entry `{entry_rel}`"))
}

/// Unpack and validate a `.tlb` archive.
pub fn unpack_tlb(bytes: &[u8]) -> Result<TlbArchive, String> {
    let entries = zip_read(bytes)?;
    let meta_bytes = entries
        .get(TLB_META)
        .ok_or_else(|| "tlb archive is missing `tlb.json`".to_string())?;
    let meta_text =
        std::str::from_utf8(meta_bytes).map_err(|_| "tlb.json is not valid UTF-8".to_string())?;
    let meta = parse_meta(meta_text)?;
    for name in &meta.files {
        if !entries.contains_key(name) {
            return Err(format!("tlb archive is missing declared file `{name}`"));
        }
    }
    if !entries.contains_key(&meta.entry) {
        return Err(format!("tlb archive is missing entry `{}`", meta.entry));
    }
    Ok(TlbArchive { meta, entries })
}

/// Extract the packaged `.tess` sources into `dest` and return the entry path.
pub fn extract_sources(archive: &TlbArchive, dest: &Path) -> Result<PathBuf, String> {
    fs::create_dir_all(dest).map_err(|err| format!("cannot create {}: {err}", dest.display()))?;
    for (name, data) in &archive.entries {
        let Some(rel) = name.strip_prefix(TLB_SRC_PREFIX) else {
            continue;
        };
        if !name.ends_with(".tess") {
            continue;
        }
        let target = dest.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("cannot create {}: {err}", parent.display()))?;
        }
        fs::write(&target, data).map_err(|err| format!("cannot write {}: {err}", target.display()))?;
    }
    let rel = archive
        .meta
        .entry
        .strip_prefix(TLB_SRC_PREFIX)
        .ok_or_else(|| "tlb metadata has an invalid entry".to_string())?;
    let entry_path = dest.join(rel);
    if !entry_path.is_file() {
        return Err(format!(
            "tlb archive entry `{}` was not extracted",
            archive.meta.entry
        ));
    }
    Ok(entry_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_matches_standard_vector() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn zip_round_trip_is_deterministic() {
        let entries = vec![
            ("b.txt".to_string(), b"second".to_vec()),
            ("a.txt".to_string(), b"first".to_vec()),
        ];
        let a = zip_store(&entries).expect("zip");
        let b = zip_store(&entries).expect("zip");
        assert_eq!(a, b);
        let read = zip_read(&a).expect("read");
        assert_eq!(read.get("a.txt").map(|v| v.as_slice()), Some(&b"first"[..]));
        assert_eq!(read.get("b.txt").map(|v| v.as_slice()), Some(&b"second"[..]));
    }

    #[test]
    fn zip_rejects_corruption() {
        let entries = vec![("a.txt".to_string(), b"payload".to_vec())];
        let mut archive = zip_store(&entries).expect("zip");
        let index = archive
            .windows(7)
            .position(|window| window == b"payload")
            .expect("payload");
        archive[index] ^= 0xff;
        assert!(zip_read(&archive).is_err());
    }

    #[test]
    fn tlb_round_trip_and_source_extract() {
        let sources = vec![
            ("math.tess".to_string(), "pub fn add() -> Int { return 1; }\n".to_string()),
            ("sub/util.tess".to_string(), "pub fn one() -> Int { return 1; }\n".to_string()),
        ];
        let refs = vec![TlbReference {
            alias: "base".to_string(),
            path: "dist/base/base.tlb".to_string(),
            hash: "fnv1a64:00".to_string(),
        }];
        let bytes = pack_tlb(
            "math",
            "x86_64-pc-windows-msvc",
            "math.tess",
            1,
            "fnv1a64:aa",
            b"{}",
            b"/* h */",
            b"TMB1",
            &sources,
            &refs,
        )
        .expect("pack");
        let archive = unpack_tlb(&bytes).expect("unpack");
        assert_eq!(archive.meta.alias, "math");
        assert_eq!(archive.meta.entry, "src/math.tess");
        assert_eq!(archive.meta.references, refs);
        assert!(archive.entry("plugin.mb").is_some());
        let dir = std::env::temp_dir().join(format!("tess-tlb-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let entry = extract_sources(&archive, &dir).expect("extract");
        assert_eq!(fs::read_to_string(&entry).expect("read"), sources[0].1);
        assert!(dir.join("sub").join("util.tess").is_file());
        let _ = fs::remove_dir_all(&dir);
    }
}
