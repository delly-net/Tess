//! Binary compressed MIR container (`.mb`, v0.6.5): the compact binary
//! counterpart of the mir-v1 `.mir` text.
//!
//! The container is a lossless, byte-for-byte 1:1 mapping of the rendered
//! `.mir` text: [`encode`] compresses the exact text bytes and [`decode`]
//! restores them unchanged. Its only purpose is to reduce the on-disk size of
//! intermediate-representation files; `tessrc build <file.mb>` decodes the text
//! and feeds it to the existing `.mir` parser ([`super::parse::parse_program`]),
//! so the semantics are identical by construction.
//!
//! Layout (little-endian):
//!
//! ```text
//! offset  size  meaning
//! 0       4     magic `TMB1`
//! 4       1     format version (1)
//! 5       1     flags (0)
//! 6       2     reserved (0, 0)
//! 8       4     original `.mir` text length in bytes
//! 12      4     checksum (FNV-1a 32-bit of the original bytes)
//! 16      4     compressed payload length
//! 20      ...   LZSS token stream
//! ```
//!
//! The payload is an LZSS stream of token groups: each group starts with one
//! control byte whose bits (LSB first) select match tokens (`1`, two bytes) or
//! literal tokens (`0`, one byte). A match is the little-endian 16-bit value
//! `((len - 3) << 12) | (dist - 1)` with `len` in `3..=18` and `dist` in
//! `1..=4096`. The compressor is a deterministic greedy encoder with a single
//! 4096-slot 3-byte hash table, mirrored by
//! `compiler-tess/src/106_mir_binary.tess`.

use crate::mir::{MirProgram, MIR_SCHEMA};

/// Magic bytes at the start of every `.mb` file.
pub const MB_MAGIC: [u8; 4] = *b"TMB1";
/// Container format version.
pub const MB_VERSION: u8 = 1;
/// Fixed header length in bytes.
pub const MB_HEADER_LEN: usize = 20;

const WINDOW: usize = 4096;
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 18;
const HASH_SIZE: usize = 4096;
const HASH_MASK: usize = HASH_SIZE - 1;
/// Upper bound for the initial output allocation so a corrupt header cannot
/// request an arbitrarily large buffer.
const INITIAL_CAPACITY_CAP: usize = 1 << 20;

/// FNV-1a 32-bit checksum over the original `.mir` text bytes.
pub fn checksum(bytes: &[u8]) -> u32 {
    let mut hash: u32 = 2166136261;
    for &byte in bytes {
        hash ^= byte as u32;
        hash = hash.wrapping_mul(16777619);
    }
    hash
}

fn hash_at(source: &[u8], pos: usize) -> usize {
    let b0 = source[pos] as usize;
    let b1 = source[pos + 1] as usize;
    let b2 = source[pos + 2] as usize;
    (((b0 * 31 + b1) * 31 + b2) & HASH_MASK) as usize
}

fn read_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// Encode `.mir` text into the deterministic `.mb` container.
pub fn encode(text: &str) -> Vec<u8> {
    let source = text.as_bytes();
    let mut payload: Vec<u8> = Vec::new();
    let mut table: Vec<i64> = vec![-1; HASH_SIZE];
    let mut pos = 0usize;
    let mut control_index = 0usize;
    let mut bit = 8usize;
    while pos < source.len() {
        if bit == 8 {
            control_index = payload.len();
            payload.push(0);
            bit = 0;
        }
        let mut match_len = 0usize;
        let mut match_dist = 0usize;
        if pos + MIN_MATCH <= source.len() {
            let hash = hash_at(source, pos);
            let candidate = table[hash];
            table[hash] = pos as i64;
            if candidate >= 0 {
                let cand = candidate as usize;
                let dist = pos - cand;
                if dist >= 1 && dist <= WINDOW {
                    let mut len = 0usize;
                    while len < MAX_MATCH
                        && pos + len < source.len()
                        && source[cand + len] == source[pos + len]
                    {
                        len += 1;
                    }
                    if len >= MIN_MATCH {
                        match_len = len;
                        match_dist = dist;
                    }
                }
            }
        }
        if match_len >= MIN_MATCH {
            payload[control_index] |= 1 << bit;
            let value =
                (((match_len - MIN_MATCH) as u32) << 12) | ((match_dist - 1) as u32);
            payload.push((value & 0xff) as u8);
            payload.push(((value >> 8) & 0xff) as u8);
            pos += match_len;
        } else {
            payload.push(source[pos]);
            pos += 1;
        }
        bit += 1;
    }

    let mut out = Vec::with_capacity(MB_HEADER_LEN + payload.len());
    out.extend_from_slice(&MB_MAGIC);
    out.push(MB_VERSION);
    out.push(0);
    out.push(0);
    out.push(0);
    out.extend_from_slice(&(source.len() as u32).to_le_bytes());
    out.extend_from_slice(&checksum(source).to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&payload);
    out
}

/// Decode a `.mb` container back into the exact `.mir` text it was encoded
/// from. Every structural or integrity failure is reported as an error without
/// producing partial output.
pub fn decode(bytes: &[u8]) -> Result<String, String> {
    if bytes.len() < MB_HEADER_LEN {
        return Err("invalid `.mb` file: truncated header".to_string());
    }
    if bytes[0..4] != MB_MAGIC {
        return Err("invalid `.mb` file: bad magic (expected `TMB1`)".to_string());
    }
    if bytes[4] != MB_VERSION {
        return Err(format!(
            "unsupported `.mb` version `{}` (expected `{MB_VERSION}`)",
            bytes[4]
        ));
    }
    if bytes[5] != 0 {
        return Err(format!(
            "unsupported `.mb` flags `0x{:02x}` (expected `0`)",
            bytes[5]
        ));
    }
    if bytes[6] != 0 || bytes[7] != 0 {
        return Err("invalid `.mb` header: reserved bytes must be zero".to_string());
    }
    let original_len = read_u32(bytes, 8) as usize;
    let expected_checksum = read_u32(bytes, 12);
    let payload_len = read_u32(bytes, 16) as usize;
    let payload = &bytes[MB_HEADER_LEN..];
    if payload.len() != payload_len {
        return Err(format!(
            "invalid `.mb` file: payload length mismatch (header says {payload_len}, file has {})",
            payload.len()
        ));
    }
    let mut out: Vec<u8> = Vec::with_capacity(original_len.min(INITIAL_CAPACITY_CAP));
    let mut cursor = 0usize;
    while out.len() < original_len {
        if cursor >= payload.len() {
            return Err("truncated `.mb` token stream".to_string());
        }
        let control = payload[cursor];
        cursor += 1;
        let mut bit = 0usize;
        while bit < 8 && out.len() < original_len {
            if (control & (1 << bit)) != 0 {
                if cursor + 2 > payload.len() {
                    return Err("truncated `.mb` match token".to_string());
                }
                let value = payload[cursor] as u32 | ((payload[cursor + 1] as u32) << 8);
                cursor += 2;
                let len = ((value >> 12) as usize) + MIN_MATCH;
                let dist = ((value & 0x0fff) as usize) + 1;
                if dist > out.len() {
                    return Err(format!(
                        "invalid `.mb` match distance {dist} at output offset {}",
                        out.len()
                    ));
                }
                if out.len() + len > original_len {
                    return Err(
                        "invalid `.mb` match length exceeds declared output length".to_string()
                    );
                }
                for _ in 0..len {
                    let byte = out[out.len() - dist];
                    out.push(byte);
                }
            } else {
                if cursor >= payload.len() {
                    return Err("truncated `.mb` literal token".to_string());
                }
                out.push(payload[cursor]);
                cursor += 1;
            }
            bit += 1;
        }
    }
    if cursor != payload.len() {
        return Err("unexpected trailing bytes in `.mb` payload".to_string());
    }
    if checksum(&out) != expected_checksum {
        return Err("`.mb` checksum mismatch".to_string());
    }
    String::from_utf8(out).map_err(|_| "`.mb` payload is not valid UTF-8".to_string())
}

/// Encode a [`MirProgram`] by compressing its deterministic `.mir` render.
pub fn encode_program(program: &MirProgram) -> Vec<u8> {
    encode(&program.render())
}

/// Decode a `.mb` container and parse the restored `.mir` text.
pub fn decode_program(bytes: &[u8]) -> Result<MirProgram, String> {
    let text = decode(bytes)?;
    super::parse::parse_program(&text)
}

/// True when `bytes` starts with the `.mb` magic (diagnostic helper).
pub fn has_magic(bytes: &[u8]) -> bool {
    bytes.len() >= MB_MAGIC.len() && bytes[..MB_MAGIC.len()] == MB_MAGIC
}

/// Schema tag rendered into encoded programs (kept for symmetry with `.mir`).
pub const MB_SCHEMA: &str = MIR_SCHEMA;

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = ".mir mir-v1\n.target x86_64-unknown-linux-gnu\n\n.string .Lstr0 = \"hello world\"\n\n.func tess_fn_main () -> unit {\nbb0:\n  v0 = const string str(.Lstr0)\n  call print(v0) -> unit\n  return\n}\n";

    #[test]
    fn roundtrips_arbitrary_text() {
        for text in ["", "a", "abcabcabcabcabcabcabcabc", SAMPLE] {
            let encoded = encode(text);
            assert!(has_magic(&encoded));
            assert_eq!(decode(&encoded).expect("decode"), text);
        }
    }

    #[test]
    fn encoding_is_deterministic_and_smaller() {
        let encoded = encode(SAMPLE);
        assert_eq!(encoded, encode(SAMPLE));
        let repeated = SAMPLE.repeat(8);
        let compressed = encode(&repeated);
        assert_eq!(compressed, encode(&repeated));
        assert!(
            compressed.len() < repeated.len(),
            "expected compression: {} >= {}",
            compressed.len(),
            repeated.len()
        );
    }

    #[test]
    fn rejects_corrupt_containers() {
        let encoded = encode(SAMPLE);
        let mut bad_magic = encoded.clone();
        bad_magic[0] = b'X';
        assert!(decode(&bad_magic).unwrap_err().contains("magic"));
        let mut bad_version = encoded.clone();
        bad_version[4] = 9;
        assert!(decode(&bad_version).unwrap_err().contains("version"));
        let mut bad_flags = encoded.clone();
        bad_flags[5] = 1;
        assert!(decode(&bad_flags).unwrap_err().contains("flags"));
        let mut bad_checksum = encoded.clone();
        bad_checksum[12] ^= 0xff;
        assert!(decode(&bad_checksum).unwrap_err().contains("checksum"));
        assert!(decode(&encoded[..encoded.len() - 1])
            .unwrap_err()
            .contains("payload length"));
        assert!(decode(&encoded[..10]).unwrap_err().contains("truncated header"));
    }

    #[test]
    fn encoded_program_roundtrips_through_parser() {
        let mut program = MirProgram::new("x86_64-unknown-linux-gnu");
        program.functions.push(crate::mir::MirFunction {
            symbol: "tess_fn_main".to_string(),
            params: Vec::new(),
            ret: crate::mir::MirTy::Unit,
            blocks: vec![crate::mir::MirBlock {
                label: 0,
                instrs: vec![crate::mir::MirInstr::Const {
                    dst: 0,
                    ty: crate::mir::MirTy::String,
                    value: crate::mir::Const::Str("Hello, Tess!".to_string()),
                }],
                terminator: crate::mir::Terminator::Return(None),
            }],
            locals: Vec::new(),
            span: crate::span::Span::default(),
            export: false,
        });
        let bytes = encode_program(&program);
        let decoded = decode_program(&bytes).expect("decode program");
        assert_eq!(decoded.render(), program.render());
    }
}
