//! Source 2 KV3 v5 (`\x053VK`) string-table parser and lossless rewriter.
//!
//! In KV3 v5 blocks (`DATA`, `MDAT`, `CTRL`, `RED2`, etc.), all string literals live
//! sequentially at the start of buffer `b1` (`b1[0..str_bytes_len]`), while `b2`
//! references strings purely by 0-based index. Replacing strings in place (preserving
//! string count and order) and recompressing only `b1` leaves `b2` and any trailing
//! binary blobs completely untouched.

use std::collections::HashMap;

use crate::{Error, Result};

pub const KV3_V5_MAGIC: [u8; 4] = [0x05, b'3', b'V', b'K'];
pub const KV3_V5_HEADER_SIZE: usize = 120;
/// Maximum allowed uncompressed KV3 buffer size (prevents 4 GiB LZ4/Zstd decompression bombs).
pub const MAX_KV3_UNCOMP_BYTES: usize = 32 * 1024 * 1024;
/// Maximum allowed string table entries in a single KV3 block.
pub const MAX_KV3_STRINGS: usize = 262_144;

#[derive(Debug, Clone)]
pub struct Kv3V5Block {
    /// Full 120-byte header.
    pub header: [u8; KV3_V5_HEADER_SIZE],
    pub comp_method: u32,
    pub str_bytes_len: usize,
    pub count_ints_b1: usize,
    pub count_doubles_b1: usize,
    pub b1_uncomp: Vec<u8>,
    /// Compressed (or raw if `comp_method == 0`) bytes of `b2`, preserved verbatim.
    pub b2_uncomp_len: usize,
    pub b2_raw: Vec<u8>,
    /// Any trailing bytes after `b2` (compressed binary blobs / end marker), preserved verbatim.
    pub tail_raw: Vec<u8>,
}

impl Kv3V5Block {
    pub fn is_kv3_v5(data: &[u8]) -> bool {
        data.len() >= KV3_V5_HEADER_SIZE && data[0..4] == KV3_V5_MAGIC
    }

    pub fn parse(data: &[u8]) -> Result<Self> {
        if !Self::is_kv3_v5(data) {
            return Err(Error::InvalidKv3("not a KV3 v5 block".into()));
        }
        let mut header = [0u8; KV3_V5_HEADER_SIZE];
        header.copy_from_slice(&data[..KV3_V5_HEADER_SIZE]);

        let comp_method = read_u32(&header, 20);
        let str_bytes_len = read_u32(&header, 28) as usize;
        let count_ints_b1 = read_u32(&header, 32) as usize;
        let count_doubles_b1 = read_u32(&header, 36) as usize;
        let b1_u = read_u32(&header, 72) as usize;
        let b1_c = read_u32(&header, 76) as usize;
        let b2_u = read_u32(&header, 80) as usize;
        let b2_c = read_u32(&header, 84) as usize;

        if b1_u > MAX_KV3_UNCOMP_BYTES || b2_u > MAX_KV3_UNCOMP_BYTES {
            return Err(Error::InvalidKv3(format!(
                "KV3 uncompressed buffer size (b1={b1_u}, b2={b2_u}) exceeds {MAX_KV3_UNCOMP_BYTES} byte cap"
            )));
        }
        if str_bytes_len > b1_u {
            return Err(Error::InvalidKv3(
                "KV3 str_bytes_len exceeds uncompressed b1 length".into(),
            ));
        }

        let (b1_stored_len, b2_stored_len) = if comp_method == 0 {
            (b1_u, b2_u)
        } else {
            (b1_c, b2_c)
        };

        let b1_start = KV3_V5_HEADER_SIZE;
        let b1_end = b1_start
            .checked_add(b1_stored_len)
            .ok_or_else(|| Error::InvalidKv3("b1 size overflow".into()))?;
        let b2_end = b1_end
            .checked_add(b2_stored_len)
            .ok_or_else(|| Error::InvalidKv3("b2 size overflow".into()))?;
        if b2_end > data.len() {
            return Err(Error::InvalidKv3(format!(
                "block truncated: need {b2_end} bytes, have {}",
                data.len()
            )));
        }

        let b1_stored = &data[b1_start..b1_end];
        let b1_uncomp = match comp_method {
            0 => b1_stored.to_vec(),
            1 => lz4_flex::block::decompress(b1_stored, b1_u)
                .map_err(|e| Error::InvalidKv3(format!("LZ4 decompress b1 failed: {e}")))?,
            2 => zstd::bulk::decompress(b1_stored, b1_u)
                .map_err(|e| Error::InvalidKv3(format!("Zstd decompress b1 failed: {e}")))?,
            other => {
                return Err(Error::InvalidKv3(format!(
                    "unsupported KV3 v5 compression method {other}"
                )));
            }
        };

        if b1_uncomp.len() != b1_u {
            return Err(Error::InvalidKv3(format!(
                "b1 uncompressed length mismatch: got {}, header says {b1_u}",
                b1_uncomp.len()
            )));
        }

        // Validate b1 internal section layout:
        // [0..str_bytes_len] -> strings (null-terminated)
        // align4 -> count_ints_b1 * 4 bytes (first u32 is string count when count_ints_b1 >= 1)
        // (if count_doubles_b1 > 0: align8 -> count_doubles_b1 * 8 bytes)
        let ints_start = align_up(str_bytes_len, 4);
        let ints_bytes = count_ints_b1
            .checked_mul(4)
            .ok_or_else(|| Error::InvalidKv3("count_ints_b1 overflow".into()))?;
        let ints_end = ints_start
            .checked_add(ints_bytes)
            .ok_or_else(|| Error::InvalidKv3("b1 ints_end overflow".into()))?;
        let doubles_bytes = count_doubles_b1
            .checked_mul(8)
            .ok_or_else(|| Error::InvalidKv3("count_doubles_b1 overflow".into()))?;
        let expected_b1_end = if count_doubles_b1 > 0 {
            align_up(ints_end, 8)
                .checked_add(doubles_bytes)
                .ok_or_else(|| Error::InvalidKv3("b1 doubles end overflow".into()))?
        } else {
            ints_end
        };
        if expected_b1_end != b1_uncomp.len() {
            return Err(Error::InvalidKv3(format!(
                "unexpected b1 layout: str={str_bytes_len}, ints={count_ints_b1}, doubles={count_doubles_b1} -> expected {expected_b1_end}, actual {}",
                b1_uncomp.len()
            )));
        }

        Ok(Self {
            header,
            comp_method,
            str_bytes_len,
            count_ints_b1,
            count_doubles_b1,
            b1_uncomp,
            b2_uncomp_len: b2_u,
            b2_raw: data[b1_end..b2_end].to_vec(),
            tail_raw: data[b2_end..].to_vec(),
        })
    }

    /// Decompresses `b2` (the typed node stream) for full KV3 v5 AST parsing.
    pub fn decompress_b2(&self) -> Result<Vec<u8>> {
        if self.b2_uncomp_len > MAX_KV3_UNCOMP_BYTES {
            return Err(Error::InvalidKv3(format!(
                "KV3 b2 uncompressed size {} exceeds {MAX_KV3_UNCOMP_BYTES} byte cap",
                self.b2_uncomp_len
            )));
        }
        let out = match self.comp_method {
            0 => self.b2_raw.clone(),
            1 => lz4_flex::block::decompress(&self.b2_raw, self.b2_uncomp_len)
                .map_err(|e| Error::InvalidKv3(format!("LZ4 decompress b2 failed: {e}")))?,
            2 => zstd::bulk::decompress(&self.b2_raw, self.b2_uncomp_len)
                .map_err(|e| Error::InvalidKv3(format!("Zstd decompress b2 failed: {e}")))?,
            other => {
                return Err(Error::InvalidKv3(format!(
                    "unsupported KV3 v5 compression method {other}"
                )));
            }
        };
        if out.len() != self.b2_uncomp_len {
            return Err(Error::InvalidKv3(format!(
                "b2 uncompressed length mismatch: got {}, header says {}",
                out.len(),
                self.b2_uncomp_len
            )));
        }
        Ok(out)
    }

    /// Splits `b1[0..str_bytes_len]` into `(strings, trailing_aux_bytes)` using `b1_ints[0]`
    /// as the exact string count when `count_ints_b1 >= 1`.
    pub fn split_strings_and_aux(&self) -> Result<(Vec<String>, &[u8])> {
        if self.str_bytes_len == 0 {
            return Ok((Vec::new(), &[]));
        }
        let region = &self.b1_uncomp[..self.str_bytes_len];
        let num_strings = if self.count_ints_b1 >= 1 {
            let ints_start = align_up(self.str_bytes_len, 4);
            u32::from_le_bytes(
                self.b1_uncomp[ints_start..ints_start + 4]
                    .try_into()
                    .unwrap(),
            ) as usize
        } else {
            return Ok((Vec::new(), region));
        };

        if num_strings > MAX_KV3_STRINGS || num_strings > self.str_bytes_len {
            return Err(Error::InvalidKv3(format!(
                "KV3 string count {num_strings} invalid for str_bytes_len {}",
                self.str_bytes_len
            )));
        }

        let mut strings = Vec::with_capacity(num_strings);
        let mut pos = 0usize;
        for _ in 0..num_strings {
            let start = pos;
            while pos < region.len() && region[pos] != 0 {
                pos += 1;
            }
            if pos >= region.len() {
                return Err(Error::InvalidKv3(format!(
                    "string table truncated at string {}/{num_strings}",
                    strings.len()
                )));
            }
            strings.push(String::from_utf8_lossy(&region[start..pos]).into_owned());
            pos += 1; // skip NUL
        }
        Ok((strings, &region[pos..]))
    }

    /// Returns all strings in the KV3 v5 string table (`b1[0..str_bytes_len]`).
    pub fn strings(&self) -> Result<Vec<String>> {
        Ok(self.split_strings_and_aux()?.0)
    }

    /// Rewrites matching strings in `b1` (exact case-insensitive match on normalized paths,
    /// preserving string count, indices, and any trailing `aux_b1` bytes).
    pub fn rewrite_strings(&mut self, map: &HashMap<String, String>) -> Result<usize> {
        if self.str_bytes_len == 0 || map.is_empty() {
            return Ok(0);
        }

        let (mut strings, aux_bytes_ref) = self.split_strings_and_aux()?;
        let aux_bytes = aux_bytes_ref.to_vec();
        let mut replaced = 0usize;
        for s in &mut strings {
            let norm = s.replace('\\', "/").to_ascii_lowercase();
            if let Some(new_val) = map.get(&norm) {
                *s = new_val.clone();
                replaced += 1;
            }
        }
        if replaced == 0 {
            return Ok(0);
        }

        let ints_start = align_up(self.str_bytes_len, 4);
        let ints_end = ints_start + self.count_ints_b1 * 4;
        let ints_bytes = self.b1_uncomp[ints_start..ints_end].to_vec();
        let doubles_bytes = if self.count_doubles_b1 > 0 {
            let d_start = align_up(ints_end, 8);
            self.b1_uncomp[d_start..d_start + self.count_doubles_b1 * 8].to_vec()
        } else {
            Vec::new()
        };

        let mut new_b1 = Vec::with_capacity(self.b1_uncomp.len() + 256);
        for s in &strings {
            new_b1.extend_from_slice(s.as_bytes());
            new_b1.push(0);
        }
        new_b1.extend_from_slice(&aux_bytes);
        let new_str_bytes_len = new_b1.len();
        pad_to(&mut new_b1, 4);
        new_b1.extend_from_slice(&ints_bytes);
        if self.count_doubles_b1 > 0 {
            pad_to(&mut new_b1, 8);
            new_b1.extend_from_slice(&doubles_bytes);
        }

        self.str_bytes_len = new_str_bytes_len;
        self.b1_uncomp = new_b1;
        Ok(replaced)
    }

    /// Serializes the KV3 v5 block back to bytes using the original compression method.
    pub fn serialize(&self) -> Result<Vec<u8>> {
        let b1_u = u32::try_from(self.b1_uncomp.len())
            .map_err(|_| Error::InvalidKv3("b1 exceeds 4 GiB".into()))?;
        let str_len = u32::try_from(self.str_bytes_len)
            .map_err(|_| Error::InvalidKv3("string table exceeds 4 GiB".into()))?;

        let (b1_stored, b1_c_field, b2_c_field) = match self.comp_method {
            0 => (self.b1_uncomp.clone(), 0u32, 0u32),
            1 => {
                let comp = lz4_flex::block::compress(&self.b1_uncomp);
                let c_len = u32::try_from(comp.len())
                    .map_err(|_| Error::InvalidKv3("compressed b1 exceeds 4 GiB".into()))?;
                let b2_c = u32::try_from(self.b2_raw.len())
                    .map_err(|_| Error::InvalidKv3("compressed b2 exceeds 4 GiB".into()))?;
                (comp, c_len, b2_c)
            }
            2 => {
                let comp = zstd::bulk::compress(&self.b1_uncomp, 3)
                    .map_err(|e| Error::InvalidKv3(format!("Zstd compress b1 failed: {e}")))?;
                let c_len = u32::try_from(comp.len())
                    .map_err(|_| Error::InvalidKv3("compressed b1 exceeds 4 GiB".into()))?;
                let b2_c = u32::try_from(self.b2_raw.len())
                    .map_err(|_| Error::InvalidKv3("compressed b2 exceeds 4 GiB".into()))?;
                (comp, c_len, b2_c)
            }
            other => {
                return Err(Error::InvalidKv3(format!(
                    "unsupported compression method {other}"
                )));
            }
        };

        let uncomp_total = b1_u
            .checked_add(self.b2_uncomp_len as u32)
            .ok_or_else(|| Error::InvalidKv3("uncompressed total overflow".into()))?;
        let comp_total = if self.comp_method == 0 {
            uncomp_total
        } else {
            b1_c_field
                .checked_add(b2_c_field)
                .ok_or_else(|| Error::InvalidKv3("compressed total overflow".into()))?
        };

        let mut hdr = self.header;
        write_u32(&mut hdr, 28, str_len);
        write_u32(&mut hdr, 48, uncomp_total);
        write_u32(&mut hdr, 52, comp_total);
        write_u32(&mut hdr, 72, b1_u);
        write_u32(&mut hdr, 76, b1_c_field);
        write_u32(&mut hdr, 80, self.b2_uncomp_len as u32);
        write_u32(&mut hdr, 84, b2_c_field);

        let mut out = Vec::with_capacity(
            KV3_V5_HEADER_SIZE + b1_stored.len() + self.b2_raw.len() + self.tail_raw.len(),
        );
        out.extend_from_slice(&hdr);
        out.extend_from_slice(&b1_stored);
        out.extend_from_slice(&self.b2_raw);
        out.extend_from_slice(&self.tail_raw);
        Ok(out)
    }
}

fn read_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

fn write_u32(buf: &mut [u8], off: usize, val: u32) {
    buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
}

fn align_up(n: usize, align: usize) -> usize {
    (n + (align - 1)) & !(align - 1)
}

fn pad_to(buf: &mut Vec<u8>, align: usize) {
    let target = align_up(buf.len(), align);
    buf.resize(target, 0);
}
