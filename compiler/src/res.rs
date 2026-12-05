//! Self-hosted Windows resource compiler (v0.5 M22L).
//!
//! Parses the restricted `resources/tess.rc` subset used by the bootstrap
//! compiler: `ICON`, `VERSIONINFO`, `StringFileInfo` and `VarFileInfo`.
//! The result is a COFF x64 object with a single `.rsrc` section; the PE
//! linker merges that section and publishes it through the resource data
//! directory. No external resource compiler (`llvm-rc`, `rc.exe`) is invoked.
//!
//! Resource directory fields that hold RVAs are emitted as COFF
//! `IMAGE_REL_AMD64_ADDR32NB` relocations against the section symbol `.rsrc`,
//! so the linker can fill in the final address after layout. Output is
//! deterministic: no timestamps, no absolute paths, stable ordering.

use std::fs;
use std::path::{Path, PathBuf};

use crate::obj::{ObjectFile, ObjectFormat, RelocKind, Relocation, SectionKind, Symbol};

/// `RT_ICON`: a single icon image.
pub const RT_ICON: u32 = 3;
/// `RT_GROUP_ICON`: a group icon directory referencing `RT_ICON` images.
pub const RT_GROUP_ICON: u32 = 14;
/// `RT_VERSION`: a `VS_VERSIONINFO` structure.
pub const RT_VERSION: u32 = 16;

const DEFAULT_LANGUAGE: u16 = 0x0409;
const VS_FFI_SIGNATURE: u32 = 0xFEEF_04BD;
const VS_FFI_STRUCVERSION: u32 = 0x0001_0000;

/// Compile `input` (an `.rc` script) into a COFF object at `output`.
///
/// Relative icon paths are resolved against the current working directory
/// first (matching `llvm-rc`) and then against the script's directory.
pub fn compile_file(input: &Path, output: &Path) -> Result<(), String> {
    let text = fs::read_to_string(input)
        .map_err(|error| format!("cannot read {}: {error}", input.display()))?;
    let mut directories: Vec<PathBuf> = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        directories.push(cwd);
    }
    if let Some(parent) = input.parent() {
        if !parent.as_os_str().is_empty() {
            directories.push(parent.to_path_buf());
        } else {
            directories.push(PathBuf::from("."));
        }
    }
    let object = compile_script(&text, &input.display().to_string(), &directories)?;
    let bytes = object.write()?;
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
    }
    fs::write(output, bytes)
        .map_err(|error| format!("cannot write {}: {error}", output.display()))?;
    Ok(())
}

/// Parse and encode a resource script. `directories` are searched in order for
/// relative `ICON` paths.
pub fn compile_script(
    text: &str,
    source_name: &str,
    directories: &[PathBuf],
) -> Result<ObjectFile, String> {
    let spec = Parser::new(text, source_name)?.parse()?;
    build_object(&spec, directories)
}

// ---------------------------------------------------------------------------
// Lexer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum TokenKind {
    Ident(String),
    Number(u32),
    Str(String),
    LBrace,
    RBrace,
    Comma,
    Eof,
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokenKind,
    line: usize,
}

fn lex(text: &str, source: &str) -> Result<Vec<Token>, String> {
    let bytes: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0;
    let mut line = 1;
    while index < bytes.len() {
        let ch = bytes[index];
        if ch == '\n' {
            line += 1;
            index += 1;
            continue;
        }
        if ch.is_whitespace() {
            index += 1;
            continue;
        }
        if ch == '/' && index + 1 < bytes.len() && bytes[index + 1] == '/' {
            while index < bytes.len() && bytes[index] != '\n' {
                index += 1;
            }
            continue;
        }
        if ch == '/' && index + 1 < bytes.len() && bytes[index + 1] == '*' {
            index += 2;
            let start = line;
            loop {
                if index + 1 >= bytes.len() {
                    return Err(format!(
                        "{source}: line {start}: unterminated block comment"
                    ));
                }
                if bytes[index] == '*' && bytes[index + 1] == '/' {
                    index += 2;
                    break;
                }
                if bytes[index] == '\n' {
                    line += 1;
                }
                index += 1;
            }
            continue;
        }
        match ch {
            '{' => {
                tokens.push(Token {
                    kind: TokenKind::LBrace,
                    line,
                });
                index += 1;
            }
            '}' => {
                tokens.push(Token {
                    kind: TokenKind::RBrace,
                    line,
                });
                index += 1;
            }
            ',' => {
                tokens.push(Token {
                    kind: TokenKind::Comma,
                    line,
                });
                index += 1;
            }
            '"' => {
                let start = line;
                index += 1;
                let mut value = String::new();
                loop {
                    let Some(&next) = bytes.get(index) else {
                        return Err(format!("{source}: line {start}: unterminated string"));
                    };
                    if next == '"' {
                        index += 1;
                        break;
                    }
                    if next == '\\' {
                        index += 1;
                        let Some(&escaped) = bytes.get(index) else {
                            return Err(format!("{source}: line {start}: unterminated string"));
                        };
                        match escaped {
                            'n' => value.push('\n'),
                            'r' => value.push('\r'),
                            't' => value.push('\t'),
                            '"' => value.push('"'),
                            '\\' => value.push('\\'),
                            other => {
                                value.push('\\');
                                value.push(other);
                            }
                        }
                        index += 1;
                        continue;
                    }
                    if next == '\n' {
                        return Err(format!("{source}: line {start}: unterminated string"));
                    }
                    value.push(next);
                    index += 1;
                }
                tokens.push(Token {
                    kind: TokenKind::Str(value),
                    line,
                });
            }
            _ if ch.is_ascii_digit() => {
                let start = index;
                if ch == '0'
                    && index + 1 < bytes.len()
                    && (bytes[index + 1] == 'x' || bytes[index + 1] == 'X')
                {
                    index += 2;
                    while index < bytes.len() && bytes[index].is_ascii_hexdigit() {
                        index += 1;
                    }
                    let digits: String = bytes[start + 2..index].iter().collect();
                    if digits.is_empty() {
                        return Err(format!(
                            "{source}: line {line}: malformed hexadecimal number"
                        ));
                    }
                    let value = u32::from_str_radix(&digits, 16).map_err(|_| {
                        format!("{source}: line {line}: hexadecimal number out of range")
                    })?;
                    if index < bytes.len() && (bytes[index] == 'L' || bytes[index] == 'l') {
                        index += 1;
                    }
                    tokens.push(Token {
                        kind: TokenKind::Number(value),
                        line,
                    });
                } else {
                    while index < bytes.len() && bytes[index].is_ascii_digit() {
                        index += 1;
                    }
                    let digits: String = bytes[start..index].iter().collect();
                    let value = digits
                        .parse::<u32>()
                        .map_err(|_| format!("{source}: line {line}: number out of range"))?;
                    if index < bytes.len() && (bytes[index] == 'L' || bytes[index] == 'l') {
                        index += 1;
                    }
                    tokens.push(Token {
                        kind: TokenKind::Number(value),
                        line,
                    });
                }
            }
            _ if ch.is_ascii_alphabetic() || ch == '_' => {
                let start = index;
                while index < bytes.len()
                    && (bytes[index].is_ascii_alphanumeric() || bytes[index] == '_')
                {
                    index += 1;
                }
                let identifier: String = bytes[start..index].iter().collect();
                tokens.push(Token {
                    kind: TokenKind::Ident(identifier),
                    line,
                });
            }
            other => {
                return Err(format!(
                    "{source}: line {line}: unexpected character `{other}`"
                ));
            }
        }
    }
    tokens.push(Token {
        kind: TokenKind::Eof,
        line,
    });
    Ok(tokens)
}

// ---------------------------------------------------------------------------
// Parser
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct Spec {
    icons: Vec<IconDecl>,
    version: Option<VersionDecl>,
}

#[derive(Debug)]
struct IconDecl {
    id: u32,
    path: String,
    line: usize,
}

#[derive(Debug)]
struct StringTable {
    key: String,
    values: Vec<(String, String)>,
}

#[derive(Debug)]
struct VersionDecl {
    id: u32,
    file_version: [u32; 4],
    product_version: [u32; 4],
    flags_mask: u32,
    flags: u32,
    file_os: u32,
    file_type: u32,
    file_sub_type: u32,
    string_tables: Vec<StringTable>,
    translations: Vec<(u16, u16)>,
}

impl VersionDecl {
    fn new(id: u32) -> Self {
        Self {
            id,
            file_version: [0, 0, 0, 0],
            product_version: [0, 0, 0, 0],
            flags_mask: 0x3f,
            flags: 0,
            file_os: 0x40004,
            file_type: 1,
            file_sub_type: 0,
            string_tables: Vec::new(),
            translations: Vec::new(),
        }
    }

    fn language(&self) -> u16 {
        self.translations
            .first()
            .map(|(language, _)| *language)
            .unwrap_or(DEFAULT_LANGUAGE)
    }
}

struct Parser {
    tokens: Vec<Token>,
    position: usize,
    source: String,
}

impl Parser {
    fn new(text: &str, source: &str) -> Result<Self, String> {
        Ok(Self {
            tokens: lex(text, source)?,
            position: 0,
            source: source.to_string(),
        })
    }

    fn error_at(&self, line: usize, message: impl Into<String>) -> String {
        format!("{}: line {line}: {}", self.source, message.into())
    }

    fn peek(&self) -> &Token {
        &self.tokens[self.position]
    }

    fn current_line(&self) -> usize {
        self.peek().line
    }

    fn advance(&mut self) -> Token {
        let token = self.tokens[self.position].clone();
        if self.position + 1 < self.tokens.len() {
            self.position += 1;
        }
        token
    }

    fn at_eof(&self) -> bool {
        matches!(self.peek().kind, TokenKind::Eof)
    }

    fn at_ident(&self, expected: &str) -> bool {
        matches!(&self.peek().kind, TokenKind::Ident(name) if name.eq_ignore_ascii_case(expected))
    }

    fn expect_ident(&mut self) -> Result<(String, usize), String> {
        let line = self.current_line();
        match self.advance().kind {
            TokenKind::Ident(name) => Ok((name, line)),
            _ => Err(self.error_at(line, "expected an identifier")),
        }
    }

    fn expect_keyword(&mut self, keyword: &str) -> Result<usize, String> {
        let line = self.current_line();
        if self.at_ident(keyword) {
            self.advance();
            Ok(line)
        } else {
            Err(self.error_at(line, format!("expected `{keyword}`")))
        }
    }

    fn expect_number(&mut self) -> Result<u32, String> {
        let line = self.current_line();
        match self.advance().kind {
            TokenKind::Number(value) => Ok(value),
            _ => Err(self.error_at(line, "expected a number")),
        }
    }

    fn expect_string(&mut self) -> Result<String, String> {
        let line = self.current_line();
        match self.advance().kind {
            TokenKind::Str(value) => Ok(value),
            _ => Err(self.error_at(line, "expected a quoted string")),
        }
    }

    fn expect_comma(&mut self) -> Result<(), String> {
        let line = self.current_line();
        match self.advance().kind {
            TokenKind::Comma => Ok(()),
            _ => Err(self.error_at(line, "expected `,`")),
        }
    }

    fn parse(mut self) -> Result<Spec, String> {
        let mut spec = Spec::default();
        while !self.at_eof() {
            let id_line = self.current_line();
            let id = match self.advance().kind {
                TokenKind::Number(value) => value,
                _ => return Err(self.error_at(id_line, "expected a numeric resource identifier")),
            };
            let (kind, kind_line) = self.expect_ident()?;
            let upper = kind.to_ascii_uppercase();
            match upper.as_str() {
                "ICON" => {
                    let path = self.expect_string()?;
                    spec.icons.push(IconDecl {
                        id,
                        path,
                        line: kind_line,
                    });
                }
                "VERSIONINFO" => {
                    if spec.version.is_some() {
                        return Err(self.error_at(kind_line, "duplicate VERSIONINFO block"));
                    }
                    spec.version = Some(self.parse_version(id)?);
                }
                other => {
                    return Err(self.error_at(
                        kind_line,
                        format!(
                            "unsupported resource type `{other}`; only ICON and VERSIONINFO are supported"
                        ),
                    ))
                }
            }
        }
        if spec.icons.is_empty() && spec.version.is_none() {
            return Err(format!("{}: no resources found", self.source));
        }
        Ok(spec)
    }

    fn parse_version(&mut self, id: u32) -> Result<VersionDecl, String> {
        let mut version = VersionDecl::new(id);
        loop {
            let line = self.current_line();
            let (name, _) = self.expect_ident()?;
            match name.to_ascii_uppercase().as_str() {
                "FILEVERSION" => version.file_version = self.parse_quad()?,
                "PRODUCTVERSION" => version.product_version = self.parse_quad()?,
                "FILEFLAGSMASK" => version.flags_mask = self.expect_number()?,
                "FILEFLAGS" => version.flags = self.expect_number()?,
                "FILEOS" => version.file_os = self.expect_number()?,
                "FILETYPE" => version.file_type = self.expect_number()?,
                "FILESUBTYPE" => version.file_sub_type = self.expect_number()?,
                "BEGIN" => {
                    self.parse_version_body(&mut version)?;
                    return Ok(version);
                }
                other => {
                    return Err(
                        self.error_at(line, format!("unexpected VERSIONINFO field `{other}`"))
                    )
                }
            }
        }
    }

    fn parse_quad(&mut self) -> Result<[u32; 4], String> {
        let mut values = [0u32; 4];
        for (index, slot) in values.iter_mut().enumerate() {
            if index > 0 {
                self.expect_comma()?;
            }
            let line = self.current_line();
            let value = self.expect_number()?;
            if value > 0xffff {
                return Err(self.error_at(line, "version component exceeds 65535"));
            }
            *slot = value;
        }
        Ok(values)
    }

    fn parse_version_body(&mut self, version: &mut VersionDecl) -> Result<(), String> {
        loop {
            if self.at_ident("END") {
                self.advance();
                return Ok(());
            }
            let (block, line) = self.expect_ident()?;
            if !block.eq_ignore_ascii_case("BLOCK") {
                return Err(self.error_at(line, format!("expected `BLOCK`, found `{block}`")));
            }
            let name = self.expect_string()?;
            self.expect_keyword("BEGIN")?;
            if name.eq_ignore_ascii_case("StringFileInfo") {
                self.parse_string_file_info(version)?;
            } else if name.eq_ignore_ascii_case("VarFileInfo") {
                self.parse_var_file_info(version)?;
            } else {
                return Err(self.error_at(line, format!("unsupported VERSIONINFO block `{name}`")));
            }
        }
    }

    fn parse_string_file_info(&mut self, version: &mut VersionDecl) -> Result<(), String> {
        loop {
            if self.at_ident("END") {
                self.advance();
                return Ok(());
            }
            let (block, line) = self.expect_ident()?;
            if !block.eq_ignore_ascii_case("BLOCK") {
                return Err(self.error_at(line, "expected a StringFileInfo table BLOCK"));
            }
            let key = self.expect_string()?;
            self.expect_keyword("BEGIN")?;
            let mut table = StringTable {
                key,
                values: Vec::new(),
            };
            loop {
                if self.at_ident("END") {
                    self.advance();
                    break;
                }
                let (value_keyword, value_line) = self.expect_ident()?;
                if !value_keyword.eq_ignore_ascii_case("VALUE") {
                    return Err(self.error_at(value_line, "expected `VALUE` in a string table"));
                }
                let name = self.expect_string()?;
                self.expect_comma()?;
                let value = self.expect_string()?;
                table.values.push((name, value));
            }
            version.string_tables.push(table);
        }
    }

    fn parse_var_file_info(&mut self, version: &mut VersionDecl) -> Result<(), String> {
        loop {
            if self.at_ident("END") {
                self.advance();
                return Ok(());
            }
            let (value_keyword, line) = self.expect_ident()?;
            if !value_keyword.eq_ignore_ascii_case("VALUE") {
                return Err(self.error_at(line, "expected `VALUE` in VarFileInfo"));
            }
            let name = self.expect_string()?;
            if !name.eq_ignore_ascii_case("Translation") {
                return Err(self.error_at(line, format!("unsupported VarFileInfo value `{name}`")));
            }
            let mut numbers = Vec::new();
            while matches!(self.peek().kind, TokenKind::Comma) {
                self.advance();
                numbers.push(self.expect_number()?);
            }
            if numbers.is_empty() || numbers.len() % 2 != 0 {
                return Err(self.error_at(line, "Translation requires language/codepage pairs"));
            }
            for pair in numbers.chunks_exact(2) {
                let language = pair[0];
                let codepage = pair[1];
                if language > 0xffff || codepage > 0xffff {
                    return Err(self.error_at(line, "Translation values exceed 65535"));
                }
                version
                    .translations
                    .push((language as u16, codepage as u16));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// ICO parsing
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct IconImage {
    width: u8,
    height: u8,
    color_count: u8,
    planes: u16,
    bit_count: u16,
    data: Vec<u8>,
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn parse_ico(bytes: &[u8], path: &Path) -> Result<Vec<IconImage>, String> {
    let malformed = |detail: &str| format!("{}: malformed icon: {detail}", path.display());
    if bytes.len() < 6 {
        return Err(malformed("truncated ICONDIR header"));
    }
    let reserved = read_u16(bytes, 0).ok_or_else(|| malformed("truncated ICONDIR"))?;
    let kind = read_u16(bytes, 2).ok_or_else(|| malformed("truncated ICONDIR"))?;
    let count = read_u16(bytes, 4).ok_or_else(|| malformed("truncated ICONDIR"))? as usize;
    if reserved != 0 || kind != 1 {
        return Err(malformed("not a Windows icon file"));
    }
    if count == 0 {
        return Err(malformed("icon contains no images"));
    }
    let table_end = 6 + count * 16;
    if bytes.len() < table_end {
        return Err(malformed("truncated ICONDIR entries"));
    }
    let mut images = Vec::with_capacity(count);
    for index in 0..count {
        let base = 6 + index * 16;
        let width = bytes[base];
        let height = bytes[base + 1];
        let color_count = bytes[base + 2];
        let planes = read_u16(bytes, base + 4).unwrap_or(0);
        let bit_count = read_u16(bytes, base + 6).unwrap_or(0);
        let size = read_u32(bytes, base + 8).unwrap_or(0) as usize;
        let offset = read_u32(bytes, base + 12).unwrap_or(0) as usize;
        let end = offset
            .checked_add(size)
            .ok_or_else(|| malformed("icon image offset overflow"))?;
        if size == 0 || end > bytes.len() {
            return Err(malformed("icon image outside file bounds"));
        }
        images.push(IconImage {
            width,
            height,
            color_count,
            planes,
            bit_count,
            data: bytes[offset..end].to_vec(),
        });
    }
    Ok(images)
}

// ---------------------------------------------------------------------------
// Resource assembly
// ---------------------------------------------------------------------------

fn utf16(value: &str) -> Vec<u8> {
    value
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect()
}

fn align4(value: usize) -> usize {
    (value + 3) & !3
}

/// Pad a block body so that a member following it is DWORD-aligned relative to
/// the start of the owning block (whose header is six bytes wide).
fn pad_block_body(body: &mut Vec<u8>) {
    while (6 + body.len()) % 4 != 0 {
        body.push(0);
    }
}

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

/// Build one DWORD-aligned `VS_VERSIONINFO`-style block.
fn version_block(
    key: &str,
    value_length: u16,
    value_type: u16,
    value: &[u8],
    children: &[Vec<u8>],
) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    body.extend_from_slice(&utf16(key));
    push_u16(&mut body, 0);
    pad_block_body(&mut body);
    body.extend_from_slice(value);
    pad_block_body(&mut body);
    for child in children {
        body.extend_from_slice(child);
    }
    pad_block_body(&mut body);
    let total = 6usize
        .checked_add(body.len())
        .ok_or_else(|| "version resource is too large".to_string())?;
    let length = u16::try_from(total)
        .map_err(|_| "version resource block exceeds 65535 bytes".to_string())?;
    let mut out = Vec::with_capacity(total);
    push_u16(&mut out, length);
    push_u16(&mut out, value_length);
    push_u16(&mut out, value_type);
    out.extend_from_slice(&body);
    Ok(out)
}

fn fixed_file_info(version: &VersionDecl) -> Vec<u8> {
    let mut info = Vec::with_capacity(52);
    push_u32(&mut info, VS_FFI_SIGNATURE);
    push_u32(&mut info, VS_FFI_STRUCVERSION);
    push_u32(
        &mut info,
        (version.file_version[0] << 16) | version.file_version[1],
    );
    push_u32(
        &mut info,
        (version.file_version[2] << 16) | version.file_version[3],
    );
    push_u32(
        &mut info,
        (version.product_version[0] << 16) | version.product_version[1],
    );
    push_u32(
        &mut info,
        (version.product_version[2] << 16) | version.product_version[3],
    );
    push_u32(&mut info, version.flags_mask);
    push_u32(&mut info, version.flags);
    push_u32(&mut info, version.file_os);
    push_u32(&mut info, version.file_type);
    push_u32(&mut info, version.file_sub_type);
    push_u32(&mut info, 0);
    push_u32(&mut info, 0);
    info
}

fn build_version_resource(version: &VersionDecl) -> Result<Vec<u8>, String> {
    let mut tables = Vec::new();
    for table in &version.string_tables {
        let mut values = Vec::new();
        for (name, value) in &table.values {
            let units = u16::try_from(value.encode_utf16().count() + 1)
                .map_err(|_| "version string exceeds 65534 UTF-16 units".to_string())?;
            let mut data = utf16(value);
            push_u16(&mut data, 0);
            values.push(version_block(name, units, 1, &data, &[])?);
        }
        tables.push(version_block(&table.key, 0, 1, &[], &values)?);
    }
    let string_file_info = version_block("StringFileInfo", 0, 1, &[], &tables)?;

    let mut children = vec![string_file_info];
    if !version.translations.is_empty() {
        let mut translation = Vec::new();
        for (language, codepage) in &version.translations {
            push_u16(&mut translation, *language);
            push_u16(&mut translation, *codepage);
        }
        let var = version_block(
            "Translation",
            translation.len() as u16,
            0,
            &translation,
            &[],
        )?;
        children.push(version_block("VarFileInfo", 0, 1, &[], &[var])?);
    }

    let fixed = fixed_file_info(version);
    version_block("VS_VERSION_INFO", fixed.len() as u16, 0, &fixed, &children)
}

fn build_group_icon(images: &[IconImage], ids: &[u16]) -> Vec<u8> {
    let mut out = Vec::new();
    push_u16(&mut out, 0);
    push_u16(&mut out, 1);
    push_u16(&mut out, images.len() as u16);
    for (image, id) in images.iter().zip(ids) {
        out.push(image.width);
        out.push(image.height);
        out.push(image.color_count);
        out.push(0);
        push_u16(&mut out, image.planes);
        push_u16(&mut out, image.bit_count);
        push_u32(&mut out, image.data.len() as u32);
        push_u16(&mut out, *id);
    }
    out
}

struct NameNode {
    id: u32,
    data: Vec<u8>,
}

struct TypeNode {
    id: u32,
    names: Vec<NameNode>,
}

fn build_object(spec: &Spec, directories: &[PathBuf]) -> Result<ObjectFile, String> {
    let language = spec
        .version
        .as_ref()
        .map(VersionDecl::language)
        .unwrap_or(DEFAULT_LANGUAGE);

    let mut types: Vec<TypeNode> = Vec::new();
    let mut icon_names: Vec<NameNode> = Vec::new();
    let mut group_names: Vec<NameNode> = Vec::new();
    let mut next_icon_id: u32 = 1;

    for declaration in &spec.icons {
        let path = resolve_icon_path(&declaration.path, directories).ok_or_else(|| {
            format!(
                "line {}: icon file not found: {}",
                declaration.line, declaration.path
            )
        })?;
        let bytes =
            fs::read(&path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let images = parse_ico(&bytes, &path)?;
        let ids: Vec<u16> = (0..images.len())
            .map(|_| {
                let id = next_icon_id;
                next_icon_id += 1;
                id as u16
            })
            .collect();
        for (image, id) in images.iter().zip(&ids) {
            icon_names.push(NameNode {
                id: *id as u32,
                data: image.data.clone(),
            });
        }
        group_names.push(NameNode {
            id: declaration.id,
            data: build_group_icon(&images, &ids),
        });
    }

    if !icon_names.is_empty() {
        types.push(TypeNode {
            id: RT_ICON,
            names: icon_names,
        });
        types.push(TypeNode {
            id: RT_GROUP_ICON,
            names: group_names,
        });
    }
    if let Some(version) = &spec.version {
        types.push(TypeNode {
            id: RT_VERSION,
            names: vec![NameNode {
                id: version.id,
                data: build_version_resource(version)?,
            }],
        });
    }
    types.sort_by_key(|entry| entry.id);
    for entry in &mut types {
        entry.names.sort_by_key(|name| name.id);
    }

    let (section, relocs) = serialize_resource_section(&types, language)?;

    let mut object = ObjectFile::new(ObjectFormat::CoffX64);
    let index = object.section_index(".rsrc", SectionKind::Resource);
    object.sections[index].align = 4;
    object.sections[index].data = section.clone();
    object.sections[index].relocs = relocs;
    object.symbols.push(Symbol {
        name: ".rsrc".to_string(),
        section: Some(index),
        value: 0,
        size: section.len() as u64,
        global: false,
        function: false,
        prologue_size: 0,
        stack_size: 0,
    });
    Ok(object)
}

fn resolve_icon_path(value: &str, directories: &[PathBuf]) -> Option<PathBuf> {
    let candidate = Path::new(value);
    if candidate.is_absolute() {
        return candidate.is_file().then(|| candidate.to_path_buf());
    }
    for directory in directories {
        let path = directory.join(candidate);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

fn serialize_resource_section(
    types: &[TypeNode],
    language: u16,
) -> Result<(Vec<u8>, Vec<Relocation>), String> {
    #[derive(Clone, Copy)]
    enum Target {
        Subdir(usize),
        Data(usize),
    }

    let mut directories: Vec<Vec<(u32, Target)>> = vec![Vec::new()];
    let mut data: Vec<Vec<u8>> = Vec::new();

    let mut type_entries = Vec::new();
    for entry in types {
        let type_directory = directories.len();
        directories.push(Vec::new());
        type_entries.push((entry.id, Target::Subdir(type_directory)));
        let mut name_entries = Vec::new();
        for name in &entry.names {
            let name_directory = directories.len();
            directories.push(Vec::new());
            name_entries.push((name.id, Target::Subdir(name_directory)));
            let data_index = data.len();
            data.push(name.data.clone());
            directories[name_directory].push((language as u32, Target::Data(data_index)));
        }
        directories[type_directory] = name_entries;
    }
    directories[0] = type_entries;

    let mut directory_offsets = Vec::with_capacity(directories.len());
    let mut cursor: u32 = 0;
    for entries in &directories {
        directory_offsets.push(cursor);
        cursor = cursor
            .checked_add(16 + 8 * entries.len() as u32)
            .ok_or_else(|| "resource section is too large".to_string())?;
    }
    let data_entry_start = cursor;
    cursor = cursor
        .checked_add(16 * data.len() as u32)
        .ok_or_else(|| "resource section is too large".to_string())?;
    let mut raw_offsets = Vec::with_capacity(data.len());
    for blob in &data {
        cursor = align4(cursor as usize) as u32;
        raw_offsets.push(cursor);
        cursor = cursor
            .checked_add(blob.len() as u32)
            .ok_or_else(|| "resource section is too large".to_string())?;
    }

    let mut section = vec![0u8; cursor as usize];
    for (index, entries) in directories.iter().enumerate() {
        let base = directory_offsets[index] as usize;
        push_u16_at(&mut section, base + 12, 0); // NumberOfNamedEntries
        push_u16_at(&mut section, base + 14, entries.len() as u16);
        for (position, (id, target)) in entries.iter().enumerate() {
            let at = base + 16 + position * 8;
            push_u32_at(&mut section, at, *id);
            let value = match *target {
                Target::Subdir(subdir) => 0x8000_0000 | directory_offsets[subdir],
                Target::Data(entry) => data_entry_start + 16 * entry as u32,
            };
            push_u32_at(&mut section, at + 4, value);
        }
    }
    for (index, blob) in data.iter().enumerate() {
        let at = data_entry_start as usize + 16 * index;
        push_u32_at(&mut section, at, 0); // OffsetToData: filled by a relocation
        push_u32_at(&mut section, at + 4, blob.len() as u32);
        push_u32_at(&mut section, at + 8, 0); // CodePage
        push_u32_at(&mut section, at + 12, 0); // Reserved
        let start = raw_offsets[index] as usize;
        section[start..start + blob.len()].copy_from_slice(blob);
    }

    let relocs = raw_offsets
        .iter()
        .enumerate()
        .map(|(index, offset)| Relocation {
            offset: data_entry_start as u64 + 16 * index as u64,
            symbol: ".rsrc".to_string(),
            kind: RelocKind::Abs32Nb,
            addend: *offset as i64,
        })
        .collect();
    Ok((section, relocs))
}

fn push_u16_at(buffer: &mut [u8], at: usize, value: u16) {
    buffer[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn push_u32_at(buffer: &mut [u8], at: usize, value: u32) {
    buffer[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_block_is_dword_aligned() {
        let block = version_block("VS_VERSION_INFO", 0, 1, &[], &[]).unwrap();
        assert_eq!(block.len() % 4, 0);
        assert_eq!(
            u16::from_le_bytes([block[0], block[1]]) as usize,
            block.len()
        );
    }

    #[test]
    fn malformed_icon_is_rejected() {
        let error = parse_ico(&[0, 0, 1, 0, 0, 0], Path::new("x.ico")).unwrap_err();
        assert!(error.contains("no images"), "{error}");
    }
}
