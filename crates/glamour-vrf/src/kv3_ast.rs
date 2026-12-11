//! Full Source 2 KV3 v5 (`\x053VK`) AST parser and serializer.
//!
//! Used to programmatically inspect and patch `.vsndstck_c`, `.vsndevts_c`,
//! `.vmat_c`, `.vmdl_c` (`MDAT`), and `.vdata_c` blocks without `resourcecompiler.exe`.

use std::collections::{HashMap, HashSet};

use crate::kv3::{
    KV3_V5_HEADER_SIZE, KV3_V5_MAGIC, Kv3V5Block, MAX_KV3_STRINGS, MAX_KV3_UNCOMP_BYTES,
    decompress_kv3_buffer,
};
use crate::{Error, Result};

const KV3_V4_MAGIC: [u8; 4] = [0x04, b'3', b'V', b'K'];
const KV3_V4_HEADER_SIZE: usize = 72;
const KV3_END_MARKER: u32 = 0xFF_EE_DD_00;

// KV3 v5 value type tags (low 7 bits; bit 0x80 indicates an extra flag byte follows).
const TY_NULL: u8 = 0x01;
const TY_BOOL: u8 = 0x02;
const TY_INT64: u8 = 0x03;
const TY_UINT64: u8 = 0x04;
const TY_DOUBLE: u8 = 0x05;
const TY_STRING: u8 = 0x06;
const TY_BINARY_BLOB: u8 = 0x07;
const TY_ARRAY: u8 = 0x08;
const TY_OBJECT: u8 = 0x09;
const TY_ARRAY_TYPED: u8 = 0x0A;
const TY_INT32: u8 = 0x0B;
const TY_UINT32: u8 = 0x0C;
const TY_BOOL_TRUE: u8 = 0x0D;
const TY_BOOL_FALSE: u8 = 0x0E;
const TY_INT64_ZERO: u8 = 0x0F;
const TY_INT64_ONE: u8 = 0x10;
const TY_DOUBLE_ZERO: u8 = 0x11;
const TY_DOUBLE_ONE: u8 = 0x12;
const TY_FLOAT: u8 = 0x13;
const TY_INT16: u8 = 0x14;
const TY_UINT16: u8 = 0x15;
const TY_INT8: u8 = 0x16;
const TY_UINT8: u8 = 0x17;
const TY_ARRAY_TYPED_BYTE_LEN: u8 = 0x18;
const TY_ARRAY_TYPED_AUX: u8 = 0x19;
const TY_INT32_ZERO: u8 = 0x1A;
const TY_INT32_ONE: u8 = 0x1B;

#[derive(Debug, Clone, PartialEq)]
pub struct Kv3Node {
    /// Optional KV3 flag byte (e.g. `1` = resource, `2` = deferred resource, `8` = multiline string).
    pub flag: u8,
    pub value: Kv3Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kv3Value {
    Null,
    Bool(bool),
    Int8(i8),
    UInt8(u8),
    Int16(i16),
    UInt16(u16),
    Int32(i32),
    UInt32(u32),
    Int64(i64),
    UInt64(u64),
    Float(f32),
    Double(f64),
    String(String),
    BinaryBlob(Vec<u8>),
    Array(Vec<Kv3Node>),
    /// Preserves exact insertion order of object keys.
    Object(Vec<(String, Kv3Node)>),
}

impl Kv3Node {
    pub fn string(s: impl Into<String>) -> Self {
        Self {
            flag: 0,
            value: Kv3Value::String(s.into()),
        }
    }

    pub fn bool(b: bool) -> Self {
        Self {
            flag: 0,
            value: Kv3Value::Bool(b),
        }
    }

    pub fn double(v: f64) -> Self {
        Self {
            flag: 0,
            value: Kv3Value::Double(v),
        }
    }

    pub fn array(items: Vec<Kv3Node>) -> Self {
        Self {
            flag: 0,
            value: Kv3Value::Array(items),
        }
    }

    pub fn object(entries: Vec<(String, Kv3Node)>) -> Self {
        Self {
            flag: 0,
            value: Kv3Value::Object(entries),
        }
    }

    pub fn as_object(&self) -> Option<&[(String, Kv3Node)]> {
        match &self.value {
            Kv3Value::Object(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_object_mut(&mut self) -> Option<&mut Vec<(String, Kv3Node)>> {
        match &mut self.value {
            Kv3Value::Object(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_array_mut(&mut self) -> Option<&mut Vec<Kv3Node>> {
        match &mut self.value {
            Kv3Value::Array(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match &self.value {
            Kv3Value::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&Kv3Node> {
        self.as_object()?
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Kv3Node> {
        self.as_object_mut()?
            .iter_mut()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    /// Inserts or replaces a key inside an Object node.
    pub fn set_field(&mut self, key: impl Into<String>, node: Kv3Node) -> Result<()> {
        let key = key.into();
        let obj = self
            .as_object_mut()
            .ok_or_else(|| Error::InvalidKv3(format!("cannot set '{key}' on non-object")))?;
        if let Some((_, existing)) = obj.iter_mut().find(|(k, _)| k == &key) {
            *existing = node;
        } else {
            obj.push((key, node));
        }
        Ok(())
    }

    /// Returns `true` if this node or any descendant `Object` contains duplicate keys.
    pub fn has_duplicate_keys(&self) -> bool {
        match &self.value {
            Kv3Value::Object(entries) => {
                let mut seen: HashSet<&str> = HashSet::with_capacity(entries.len());
                for (k, v) in entries {
                    if !seen.insert(k.as_str()) || v.has_duplicate_keys() {
                        return true;
                    }
                }
                false
            }
            Kv3Value::Array(items) => items.iter().any(Kv3Node::has_duplicate_keys),
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Kv3Document {
    pub format_guid: [u8; 16],
    pub comp_method: u32,
    pub root: Kv3Node,
}

impl Kv3Document {
    /// Returns `true` if `raw` begins with a KV3 v4 (`\x043VK`) binary header.
    pub fn is_kv3_v4(raw: &[u8]) -> bool {
        raw.len() >= KV3_V4_HEADER_SIZE && raw[0..4] == KV3_V4_MAGIC
    }

    /// Collects all string literal values (not object keys) in this KV3 AST.
    pub fn collect_strings(&self) -> Vec<String> {
        fn walk(node: &Kv3Node, out: &mut Vec<String>) {
            match &node.value {
                Kv3Value::String(s) => out.push(s.clone()),
                Kv3Value::Array(items) => {
                    for item in items {
                        walk(item, out);
                    }
                }
                Kv3Value::Object(entries) => {
                    for (_, v) in entries {
                        walk(v, out);
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        walk(&self.root, &mut out);
        out
    }

    /// Rewrites matching string literal values (by normalized path) across this KV3 AST.
    pub fn rewrite_strings(&mut self, map: &HashMap<String, String>) -> Result<usize> {
        fn walk(node: &mut Kv3Node, map: &HashMap<String, String>) -> Result<usize> {
            let mut changed = 0usize;
            match &mut node.value {
                Kv3Value::String(s) => {
                    let norm = crate::vpk::normalize_path(s);
                    if let Some(new_val) = map.get(&norm) {
                        if new_val.as_bytes().contains(&0) {
                            return Err(Error::InvalidKv3(
                                "KV3 replacement string contains NUL byte".into(),
                            ));
                        }
                        *s = new_val.clone();
                        changed += 1;
                    }
                }
                Kv3Value::Array(items) => {
                    for item in items {
                        changed += walk(item, map)?;
                    }
                }
                Kv3Value::Object(entries) => {
                    for (_, v) in entries {
                        changed += walk(v, map)?;
                    }
                }
                _ => {}
            }
            Ok(changed)
        }
        if map.is_empty() {
            return Ok(0);
        }
        walk(&mut self.root, map)
    }

    /// Returns `true` if any object anywhere in this KV3 AST contains duplicate keys.
    pub fn has_duplicate_keys(&self) -> bool {
        self.root.has_duplicate_keys()
    }

    pub fn parse(raw: &[u8]) -> Result<Self> {
        if raw.len() >= KV3_V4_HEADER_SIZE && raw[0..4] == KV3_V4_MAGIC {
            return Self::parse_v4(raw);
        }
        let blk = Kv3V5Block::parse(raw)?;
        let (strings, aux_b1_bytes) = blk.split_strings_and_aux()?;
        let b2 = blk.decompress_b2()?;

        let h = |off: usize| u32::from_le_bytes(blk.header[off..off + 4].try_into().unwrap()) as usize;
        let frame_size = u16::from_le_bytes(blk.header[26..28].try_into().unwrap());
        let count_blobs = h(56);
        let blobs_total_bytes = h(60);
        let count_shorts_b1 = h(64);
        let sz_blob_blocks = h(68);

        let types_len = h(40);
        let b1c = h(88);
        let b2c = h(92);
        let b4c = h(96);
        let b8c = h(100);
        let count_objs = h(108);

        // Slice b1 auxiliary buffers (`aux_b2`, `aux_b4` after string count u32, and `aux_b8`).
        let aux_shorts_bytes = if count_shorts_b1 > 0 {
            let s_start = align_up(blk.str_bytes_len, 2);
            let s_bytes = count_shorts_b1
                .checked_mul(2)
                .ok_or_else(|| Error::InvalidKv3("b1_shorts size overflow".into()))?;
            let s_end = s_start
                .checked_add(s_bytes)
                .ok_or_else(|| Error::InvalidKv3("b1_shorts end overflow".into()))?;
            if s_end > blk.b1_uncomp.len() {
                return Err(Error::InvalidKv3("b1_shorts out of bounds".into()));
            }
            &blk.b1_uncomp[s_start..s_end]
        } else {
            &[]
        };
        let b1_ints_start = blk.b1_ints_start();
        let b1_ints_bytes = blk
            .count_ints_b1
            .checked_mul(4)
            .ok_or_else(|| Error::InvalidKv3("b1_ints size overflow".into()))?;
        let b1_ints_end = b1_ints_start
            .checked_add(b1_ints_bytes)
            .ok_or_else(|| Error::InvalidKv3("b1_ints end overflow".into()))?;
        if b1_ints_end > blk.b1_uncomp.len() {
            return Err(Error::InvalidKv3("b1_ints out of bounds".into()));
        }
        // Skip first u32 (num_strings) if count_ints_b1 >= 1
        let aux_ints_bytes = if blk.count_ints_b1 > 1 {
            &blk.b1_uncomp[b1_ints_start + 4..b1_ints_end]
        } else {
            &[]
        };
        let aux_doubles_bytes = if blk.count_doubles_b1 > 0 {
            let d_start = align_up(b1_ints_end, 8);
            let d_bytes = blk
                .count_doubles_b1
                .checked_mul(8)
                .ok_or_else(|| Error::InvalidKv3("b1_doubles size overflow".into()))?;
            let d_end = d_start
                .checked_add(d_bytes)
                .ok_or_else(|| Error::InvalidKv3("b1_doubles end overflow".into()))?;
            if d_end > blk.b1_uncomp.len() {
                return Err(Error::InvalidKv3("b1_doubles out of bounds".into()));
            }
            &blk.b1_uncomp[d_start..d_end]
        } else {
            &[]
        };

        // Slice b2 streams: obj_lens -> bytes1 -> align2 bytes2 -> align4 bytes4 -> align8 bytes8 -> types -> blob_sizes -> end marker -> [lz4 blob block lens].
        let mut p = 0usize;
        let obj_bytes = count_objs
            .checked_mul(4)
            .ok_or_else(|| Error::InvalidKv3("count_objs overflow".into()))?;
        let obj_lens_bytes = slice(&b2, p, obj_bytes)?;
        p += obj_bytes;

        let bytes1 = slice(&b2, p, b1c)?;
        p += b1c;

        if b2c > 0 {
            p = align_up(p, 2);
        }
        let b2_bytes = b2c
            .checked_mul(2)
            .ok_or_else(|| Error::InvalidKv3("b2c overflow".into()))?;
        let bytes2 = slice(&b2, p, b2_bytes)?;
        p += b2_bytes;

        if b4c > 0 {
            p = align_up(p, 4);
        }
        let b4_bytes = b4c
            .checked_mul(4)
            .ok_or_else(|| Error::InvalidKv3("b4c overflow".into()))?;
        let bytes4 = slice(&b2, p, b4_bytes)?;
        p += b4_bytes;

        if b8c > 0 {
            p = align_up(p, 8);
        }
        let b8_bytes = b8c
            .checked_mul(8)
            .ok_or_else(|| Error::InvalidKv3("b8c overflow".into()))?;
        let bytes8 = slice(&b2, p, b8_bytes)?;
        p += b8_bytes;

        let types = slice(&b2, p, types_len)?;
        p += types_len;

        let blob_sizes_bytes = if count_blobs > 0 {
            let blob_bytes = count_blobs
                .checked_mul(4)
                .ok_or_else(|| Error::InvalidKv3("count_blobs overflow".into()))?;
            let s = slice(&b2, p, blob_bytes)?;
            p += blob_bytes;
            s
        } else {
            &[]
        };

        if p + 4 > b2.len() {
            return Err(Error::InvalidKv3("missing KV3 end marker".into()));
        }
        let end_marker = u32::from_le_bytes(b2[p..p + 4].try_into().unwrap());
        if end_marker != KV3_END_MARKER {
            return Err(Error::InvalidKv3(format!(
                "unexpected KV3 end marker 0x{end_marker:08x} at offset {p} (b2_len={})",
                b2.len()
            )));
        }
        p += 4;

        let lz4_blob_block_lens = if sz_blob_blocks > 0 {
            slice(&b2, p, sz_blob_blocks)?
        } else {
            &[]
        };
        let blobs = decode_kv3_blobs(
            blk.comp_method,
            frame_size,
            count_blobs,
            blobs_total_bytes,
            blob_sizes_bytes,
            lz4_blob_block_lens,
            &blk.tail_raw,
        )?;

        let mut reader = Kv3Reader {
            strings: &strings,
            obj_lens: obj_lens_bytes,
            obj_pos: 0,
            obj_lens_inline_in_b4: false,
            b1: bytes1,
            b1_pos: 0,
            b2: bytes2,
            b2_pos: 0,
            b4: bytes4,
            b4_pos: 0,
            b8: bytes8,
            b8_pos: 0,
            aux_b1: aux_b1_bytes,
            aux_b1_pos: 0,
            aux_b2: aux_shorts_bytes,
            aux_b2_pos: 0,
            aux_b4: aux_ints_bytes,
            aux_b4_pos: 0,
            aux_b8: aux_doubles_bytes,
            aux_b8_pos: 0,
            types,
            ty_pos: 0,
            blobs: &blobs,
            blob_pos: 0,
            depth: 0,
            nodes_seen: 0,
            string_bytes_seen: 0,
        };

        let root = reader.read_node(None)?;

        let mut format_guid = [0u8; 16];
        format_guid.copy_from_slice(&blk.header[4..20]);
        Ok(Self {
            format_guid,
            comp_method: blk.comp_method,
            root,
        })
    }

    /// Parses a Source 2 KV3 v4 (`\x043VK`) binary block (commonly emitted by older Source 2
    /// Workshop Tools / community `.vsnd_c` compilers).
    fn parse_v4(raw: &[u8]) -> Result<Self> {
        let h = |off: usize| u32::from_le_bytes(raw[off..off + 4].try_into().unwrap()) as usize;
        let comp_method = h(20) as u32;
        let frame_size = u16::from_le_bytes(raw[26..28].try_into().unwrap());
        let count_bytes = h(28);
        let count_ints = h(32);
        let count_doubles = h(36);
        let size_strings_and_types = h(40);
        let size_uncomp = h(48);
        let size_comp = h(52);
        let count_blobs = h(56);
        let blobs_total_bytes = h(60);
        let count_shorts = h(64);
        let sz_blob_blocks = h(68);

        if size_uncomp > MAX_KV3_UNCOMP_BYTES {
            return Err(Error::InvalidKv3(format!(
                "KV3 v4 uncompressed size {size_uncomp} exceeds {MAX_KV3_UNCOMP_BYTES} byte cap"
            )));
        }

        let stored_len = if comp_method == 0 {
            size_uncomp
        } else {
            size_comp
        };
        let payload_end = KV3_V4_HEADER_SIZE
            .checked_add(stored_len)
            .ok_or_else(|| Error::InvalidKv3("KV3 v4 payload size overflow".into()))?;
        if payload_end > raw.len() {
            return Err(Error::InvalidKv3(format!(
                "KV3 v4 block truncated: need {payload_end} bytes, have {}",
                raw.len()
            )));
        }
        let stored = &raw[KV3_V4_HEADER_SIZE..payload_end];
        let buf = decompress_kv3_buffer(comp_method, stored, size_uncomp, "v4")?;

        let mut p = 0usize;
        let bytes1 = slice(&buf, p, count_bytes)?;
        p += count_bytes;

        if count_shorts > 0 {
            p = align_up(p, 2);
        }
        let shorts_bytes_len = count_shorts
            .checked_mul(2)
            .ok_or_else(|| Error::InvalidKv3("KV3 v4 count_shorts overflow".into()))?;
        let bytes2 = slice(&buf, p, shorts_bytes_len)?;
        p += shorts_bytes_len;

        if count_ints > 0 {
            p = align_up(p, 4);
        }
        let ints_bytes_len = count_ints
            .checked_mul(4)
            .ok_or_else(|| Error::InvalidKv3("KV3 v4 count_ints overflow".into()))?;
        let all_ints = slice(&buf, p, ints_bytes_len)?;
        p += ints_bytes_len;

        if count_doubles > 0 {
            p = align_up(p, 8);
        }
        let doubles_bytes_len = count_doubles
            .checked_mul(8)
            .ok_or_else(|| Error::InvalidKv3("KV3 v4 count_doubles overflow".into()))?;
        let bytes8 = slice(&buf, p, doubles_bytes_len)?;
        p += doubles_bytes_len;

        let strings_and_types = slice(&buf, p, size_strings_and_types)?;
        p += size_strings_and_types;

        let (num_strings, bytes4) = if count_ints >= 1 {
            let n = u32::from_le_bytes(all_ints[0..4].try_into().unwrap()) as usize;
            (n, &all_ints[4..])
        } else {
            (0usize, &[][..])
        };
        if num_strings > MAX_KV3_STRINGS || num_strings > size_strings_and_types {
            return Err(Error::InvalidKv3(format!(
                "KV3 v4 string count {num_strings} invalid for size_strings_and_types {size_strings_and_types}"
            )));
        }

        let mut strings = Vec::with_capacity(num_strings);
        let mut s_pos = 0usize;
        for _ in 0..num_strings {
            let start = s_pos;
            while s_pos < strings_and_types.len() && strings_and_types[s_pos] != 0 {
                s_pos += 1;
            }
            if s_pos >= strings_and_types.len() {
                return Err(Error::InvalidKv3("unterminated KV3 v4 string".into()));
            }
            strings.push(String::from_utf8_lossy(&strings_and_types[start..s_pos]).into_owned());
            s_pos += 1;
        }
        let types = &strings_and_types[s_pos..];

        let blob_sizes_bytes = if count_blobs > 0 {
            let blob_bytes = count_blobs
                .checked_mul(4)
                .ok_or_else(|| Error::InvalidKv3("KV3 v4 count_blobs overflow".into()))?;
            let s = slice(&buf, p, blob_bytes)?;
            p += blob_bytes;
            s
        } else {
            &[]
        };

        if p + 4 > buf.len() {
            return Err(Error::InvalidKv3("missing KV3 v4 end marker".into()));
        }
        let end_marker = u32::from_le_bytes(buf[p..p + 4].try_into().unwrap());
        if end_marker != KV3_END_MARKER {
            return Err(Error::InvalidKv3(format!(
                "unexpected KV3 v4 end marker 0x{end_marker:08x} at offset {p}"
            )));
        }
        p += 4;

        let lz4_blob_block_lens = if sz_blob_blocks > 0 {
            slice(&buf, p, sz_blob_blocks)?
        } else {
            &buf[p..]
        };
        let tail_raw = &raw[payload_end..];
        let blobs = decode_kv3_blobs(
            comp_method,
            frame_size,
            count_blobs,
            blobs_total_bytes,
            blob_sizes_bytes,
            lz4_blob_block_lens,
            tail_raw,
        )?;

        let mut reader = Kv3Reader {
            strings: &strings,
            obj_lens: &[],
            obj_pos: 0,
            obj_lens_inline_in_b4: true,
            b1: bytes1,
            b1_pos: 0,
            b2: bytes2,
            b2_pos: 0,
            b4: bytes4,
            b4_pos: 0,
            b8: bytes8,
            b8_pos: 0,
            aux_b1: &[],
            aux_b1_pos: 0,
            aux_b2: &[],
            aux_b2_pos: 0,
            aux_b4: &[],
            aux_b4_pos: 0,
            aux_b8: &[],
            aux_b8_pos: 0,
            types,
            ty_pos: 0,
            blobs: &blobs,
            blob_pos: 0,
            depth: 0,
            nodes_seen: 0,
            string_bytes_seen: 0,
        };

        let root = reader.read_node(None)?;
        let mut format_guid = [0u8; 16];
        format_guid.copy_from_slice(&raw[4..20]);
        Ok(Self {
            format_guid,
            comp_method,
            root,
        })
    }

    /// Serializes back to a valid KV3 v5 binary block (using uncompressed `comp=0` or LZ4 `comp=1`),
    /// preserving all `BinaryBlob` payloads losslessly.
    pub fn serialize(&self, use_lz4: bool) -> Result<Vec<u8>> {
        let mut w = Kv3Writer::default();
        w.write_node(&self.root, false)?;

        // Build b1: null-terminated strings + pad4 + num_strings u32
        let mut b1 = Vec::new();
        for s in &w.strings {
            if s.as_bytes().contains(&0) {
                return Err(Error::InvalidKv3("KV3 string contains NUL byte".into()));
            }
            b1.extend_from_slice(s.as_bytes());
            b1.push(0);
        }
        let str_bytes_len = u32::try_from(b1.len())
            .map_err(|_| Error::InvalidKv3("KV3 string table exceeds 4 GiB".into()))?;
        pad_to(&mut b1, 4);
        let num_strings_u32 = u32::try_from(w.strings.len())
            .map_err(|_| Error::InvalidKv3("KV3 string count exceeds u32".into()))?;
        b1.extend_from_slice(&num_strings_u32.to_le_bytes());

        // Prepare binary blob payload & optional LZ4 block-length table.
        let count_blobs = u32::try_from(w.blobs.len())
            .map_err(|_| Error::InvalidKv3("KV3 blob count exceeds u32".into()))?;
        let mut blobs_total_usize = 0usize;
        for blob in &w.blobs {
            blobs_total_usize = blobs_total_usize
                .checked_add(blob.len())
                .ok_or_else(|| Error::InvalidKv3("KV3 total blob bytes overflow".into()))?;
        }
        let blobs_total_u32 = u32::try_from(blobs_total_usize)
            .map_err(|_| Error::InvalidKv3("KV3 total blob bytes exceed 4 GiB".into()))?;

        let mut blob_block_lens_u16: Vec<u16> = Vec::new();
        let mut blob_tail: Vec<u8> = Vec::new();
        if !w.blobs.is_empty() {
            if use_lz4 {
                if blobs_total_usize > 0 {
                    const FRAME_SIZE: usize = 16384;
                    for blob in &w.blobs {
                        for chunk in blob.chunks(FRAME_SIZE) {
                            let comp = lz4_flex::block::compress(chunk);
                            let comp_u16 = u16::try_from(comp.len()).map_err(|_| {
                                Error::InvalidKv3("compressed KV3 blob frame exceeds u16".into())
                            })?;
                            blob_block_lens_u16.push(comp_u16);
                            blob_tail.extend_from_slice(&comp);
                        }
                    }
                }
            } else {
                blob_tail.reserve(blobs_total_usize.saturating_add(4));
                for blob in &w.blobs {
                    blob_tail.extend_from_slice(blob);
                }
            }
            blob_tail.extend_from_slice(&KV3_END_MARKER.to_le_bytes());
        }
        let sz_blob_blocks = u32::try_from(blob_block_lens_u16.len().saturating_mul(2))
            .map_err(|_| Error::InvalidKv3("KV3 blob block length table exceeds u32".into()))?;

        // Build b2: obj_lens -> bytes1 -> align2 bytes2 -> align4 bytes4 -> align8 bytes8 -> types -> blob_sizes -> end marker -> [lz4 blob block lens]
        let mut b2 = Vec::new();
        for &len in &w.obj_lens {
            b2.extend_from_slice(&len.to_le_bytes());
        }
        b2.extend_from_slice(&w.b1);
        if !w.b2.is_empty() {
            pad_to(&mut b2, 2);
            for &v in &w.b2 {
                b2.extend_from_slice(&v.to_le_bytes());
            }
        }
        if !w.b4.is_empty() {
            pad_to(&mut b2, 4);
            for &v in &w.b4 {
                b2.extend_from_slice(&v.to_le_bytes());
            }
        }
        if !w.b8.is_empty() {
            pad_to(&mut b2, 8);
            for &v in &w.b8 {
                b2.extend_from_slice(&v.to_le_bytes());
            }
        }
        b2.extend_from_slice(&w.types);
        for &bsz in &w.blob_sizes {
            b2.extend_from_slice(&bsz.to_le_bytes());
        }
        b2.extend_from_slice(&KV3_END_MARKER.to_le_bytes());
        for &blen in &blob_block_lens_u16 {
            b2.extend_from_slice(&blen.to_le_bytes());
        }

        let b1_u_u32 = u32::try_from(b1.len())
            .map_err(|_| Error::InvalidKv3("KV3 b1 exceeds 4 GiB".into()))?;
        let b2_u_u32 = u32::try_from(b2.len())
            .map_err(|_| Error::InvalidKv3("KV3 b2 exceeds 4 GiB".into()))?;

        let (comp_method, frame_size_u16, b1_stored, b2_stored, b1_c_hdr, b2_c_hdr) = if use_lz4 {
            let c1 = lz4_flex::block::compress(&b1);
            let c2 = lz4_flex::block::compress(&b2);
            let c1_len = u32::try_from(c1.len())
                .map_err(|_| Error::InvalidKv3("compressed KV3 b1 exceeds 4 GiB".into()))?;
            let c2_len = u32::try_from(c2.len())
                .map_err(|_| Error::InvalidKv3("compressed KV3 b2 exceeds 4 GiB".into()))?;
            (1u32, 16384u16, c1, c2, c1_len, c2_len)
        } else {
            (0u32, 0u16, b1.clone(), b2.clone(), 0u32, 0u32)
        };

        let uncomp_total = b1_u_u32
            .checked_add(b2_u_u32)
            .ok_or_else(|| Error::InvalidKv3("KV3 uncompressed total overflow".into()))?;
        let comp_total = if comp_method == 0 {
            uncomp_total
        } else {
            b1_c_hdr
                .checked_add(b2_c_hdr)
                .ok_or_else(|| Error::InvalidKv3("KV3 compressed total overflow".into()))?
        };

        let count_objects = u32::try_from(w.obj_lens.len())
            .map_err(|_| Error::InvalidKv3("KV3 object count exceeds u32".into()))?;
        let count_arrays = w.count_arrays;
        let count_types = u32::try_from(w.types.len())
            .map_err(|_| Error::InvalidKv3("KV3 types stream exceeds u32".into()))?;
        let count_nodes = w.count_nodes;
        let wb1_len = u32::try_from(w.b1.len())
            .map_err(|_| Error::InvalidKv3("KV3 b1 stream exceeds u32".into()))?;
        let wb2_len = u32::try_from(w.b2.len())
            .map_err(|_| Error::InvalidKv3("KV3 b2 stream exceeds u32".into()))?;
        let wb4_len = u32::try_from(w.b4.len())
            .map_err(|_| Error::InvalidKv3("KV3 b4 stream exceeds u32".into()))?;
        let wb8_len = u32::try_from(w.b8.len())
            .map_err(|_| Error::InvalidKv3("KV3 b8 stream exceeds u32".into()))?;

        let mut hdr = Vec::with_capacity(KV3_V5_HEADER_SIZE);
        hdr.extend_from_slice(&KV3_V5_MAGIC);
        hdr.extend_from_slice(&self.format_guid);
        hdr.extend_from_slice(&comp_method.to_le_bytes());
        hdr.extend_from_slice(&0u16.to_le_bytes()); // comp_dict_id
        hdr.extend_from_slice(&frame_size_u16.to_le_bytes());
        hdr.extend_from_slice(&str_bytes_len.to_le_bytes());
        hdr.extend_from_slice(&1u32.to_le_bytes()); // count_ints_b1 = 1 (num_strings)
        hdr.extend_from_slice(&0u32.to_le_bytes()); // count_doubles_b1 = 0
        hdr.extend_from_slice(&count_types.to_le_bytes());
        hdr.extend_from_slice(&(count_objects.min(0xFFFF) as u16).to_le_bytes());
        hdr.extend_from_slice(&(count_arrays.min(0xFFFF) as u16).to_le_bytes());
        hdr.extend_from_slice(&uncomp_total.to_le_bytes());
        hdr.extend_from_slice(&comp_total.to_le_bytes());
        hdr.extend_from_slice(&count_blobs.to_le_bytes());
        hdr.extend_from_slice(&blobs_total_u32.to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes()); // count_shorts_b1
        hdr.extend_from_slice(&sz_blob_blocks.to_le_bytes());
        hdr.extend_from_slice(&b1_u_u32.to_le_bytes());
        hdr.extend_from_slice(&b1_c_hdr.to_le_bytes());
        hdr.extend_from_slice(&b2_u_u32.to_le_bytes());
        hdr.extend_from_slice(&b2_c_hdr.to_le_bytes());
        hdr.extend_from_slice(&wb1_len.to_le_bytes());
        hdr.extend_from_slice(&wb2_len.to_le_bytes());
        hdr.extend_from_slice(&wb4_len.to_le_bytes());
        hdr.extend_from_slice(&wb8_len.to_le_bytes());
        hdr.extend_from_slice(&count_nodes.to_le_bytes());
        hdr.extend_from_slice(&count_objects.to_le_bytes());
        hdr.extend_from_slice(&count_arrays.to_le_bytes());
        hdr.extend_from_slice(&w.count_array_elements.to_le_bytes());
        debug_assert_eq!(hdr.len(), KV3_V5_HEADER_SIZE);

        let mut out =
            Vec::with_capacity(hdr.len() + b1_stored.len() + b2_stored.len() + blob_tail.len());
        out.extend_from_slice(&hdr);
        out.extend_from_slice(&b1_stored);
        out.extend_from_slice(&b2_stored);
        out.extend_from_slice(&blob_tail);
        Ok(out)
    }
}

fn decode_kv3_blobs(
    comp_method: u32,
    frame_size: u16,
    count_blobs: usize,
    blobs_total_bytes: usize,
    blob_sizes_bytes: &[u8],
    lz4_blob_block_lens: &[u8],
    tail_raw: &[u8],
) -> Result<Vec<Vec<u8>>> {
    if count_blobs == 0 {
        return Ok(Vec::new());
    }
    if count_blobs > MAX_KV3_NODES {
        return Err(Error::InvalidKv3(format!(
            "KV3 blob count {count_blobs} exceeds {MAX_KV3_NODES} cap"
        )));
    }
    if blobs_total_bytes > MAX_KV3_UNCOMP_BYTES {
        return Err(Error::InvalidKv3(format!(
            "KV3 total blob size {blobs_total_bytes} exceeds {MAX_KV3_UNCOMP_BYTES} byte cap"
        )));
    }
    if blob_sizes_bytes.len() != count_blobs * 4 {
        return Err(Error::InvalidKv3("KV3 blob_sizes length mismatch".into()));
    }
    let mut blob_sizes = Vec::with_capacity(count_blobs);
    let mut sum_sizes = 0usize;
    for chunk in blob_sizes_bytes.as_chunks::<4>().0 {
        let sz = u32::from_le_bytes(*chunk) as usize;
        sum_sizes = sum_sizes
            .checked_add(sz)
            .ok_or_else(|| Error::InvalidKv3("KV3 blob sizes sum overflow".into()))?;
        blob_sizes.push(sz);
    }
    if sum_sizes != blobs_total_bytes {
        return Err(Error::InvalidKv3(format!(
            "KV3 blob_sizes sum ({sum_sizes}) mismatches header blobs_bytes ({blobs_total_bytes})"
        )));
    }
    if tail_raw.len() < 4 {
        return Err(Error::InvalidKv3(
            "KV3 blob section missing trailing end marker".into(),
        ));
    }
    let trailing_marker =
        u32::from_le_bytes(tail_raw[tail_raw.len() - 4..].try_into().unwrap());
    if trailing_marker != KV3_END_MARKER {
        return Err(Error::InvalidKv3(format!(
            "unexpected KV3 blob trailing marker 0x{trailing_marker:08x}"
        )));
    }
    let blob_payload = &tail_raw[..tail_raw.len() - 4];

    if blobs_total_bytes == 0 {
        if blob_payload.is_empty() {
            return Ok(vec![Vec::new(); count_blobs]);
        }
        // Valve's resourcecompiler emits a valid 0-byte Zstd frame (e.g. 13 bytes with
        // content checksum) when comp_method == 2 and count_blobs > 0 with 0 total bytes.
        if comp_method == 2 {
            let decoded = decompress_kv3_buffer(2, blob_payload, 0, "blobs")?;
            if decoded.is_empty() {
                return Ok(vec![Vec::new(); count_blobs]);
            }
        }
        return Err(Error::InvalidKv3(format!(
            "KV3 declared 0 blob bytes but has {} trailing payload bytes",
            blob_payload.len()
        )));
    }

    let all_blobs = match comp_method {
        0 => {
            if blob_payload.len() != blobs_total_bytes {
                return Err(Error::InvalidKv3(format!(
                    "KV3 raw blob payload size {} mismatches header {blobs_total_bytes}",
                    blob_payload.len()
                )));
            }
            blob_payload.to_vec()
        }
        1 => {
            if blob_payload.is_empty() {
                return Err(Error::InvalidKv3(
                    "KV3 empty LZ4 blob payload for non-zero blobs_bytes".into(),
                ));
            }
            if blobs_total_bytes > 256 * 1024
                && blobs_total_bytes > blob_payload.len().saturating_mul(260)
            {
                return Err(Error::InvalidKv3(format!(
                    "KV3 LZ4 blob declared ratio ({blobs_total_bytes} / {}) exceeds 260x cap",
                    blob_payload.len()
                )));
            }
            if !lz4_blob_block_lens.len().is_multiple_of(2) {
                return Err(Error::InvalidKv3(
                    "KV3 LZ4 blob block-length table has odd byte length".into(),
                ));
            }
            let block_lens: Vec<usize> = lz4_blob_block_lens
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c) as usize)
                .collect();
            let fsz = if frame_size == 0 {
                16384usize
            } else {
                frame_size as usize
            };
            let mut out = vec![0u8; blobs_total_bytes];
            let mut out_pos = 0usize;
            let mut in_pos = 0usize;
            let mut blk_idx = 0usize;
            for &bsz in &blob_sizes {
                let mut rem = bsz;
                while rem > 0 {
                    let chunk_u = rem.min(fsz);
                    let &chunk_c = block_lens.get(blk_idx).ok_or_else(|| {
                        Error::InvalidKv3("KV3 LZ4 blob block-length table truncated".into())
                    })?;
                    blk_idx += 1;
                    let in_end = in_pos
                        .checked_add(chunk_c)
                        .ok_or_else(|| Error::InvalidKv3("KV3 LZ4 blob offset overflow".into()))?;
                    if in_end > blob_payload.len() {
                        return Err(Error::InvalidKv3(
                            "KV3 LZ4 blob compressed chunk exceeds tail payload".into(),
                        ));
                    }
                    let (before, after) = out.split_at_mut(out_pos);
                    let dict = &before[before.len().saturating_sub(65536)..];
                    let dst = &mut after[..chunk_u];
                    let decoded = lz4_flex::block::decompress_into_with_dict(
                        &blob_payload[in_pos..in_end],
                        dst,
                        dict,
                    )
                    .map_err(|e| Error::InvalidKv3(format!("LZ4 decompress KV3 blob failed: {e}")))?;
                    if decoded != chunk_u {
                        return Err(Error::InvalidKv3(format!(
                            "LZ4 KV3 blob chunk length mismatch: got {decoded}, expected {chunk_u}"
                        )));
                    }
                    in_pos = in_end;
                    out_pos += chunk_u;
                    rem -= chunk_u;
                }
            }
            if in_pos != blob_payload.len()
                || out_pos != blobs_total_bytes
                || blk_idx != block_lens.len()
            {
                return Err(Error::InvalidKv3(format!(
                    "KV3 LZ4 blob stream mismatch: consumed {in_pos}/{}, produced {out_pos}/{blobs_total_bytes}, blocks {blk_idx}/{}",
                    blob_payload.len(),
                    block_lens.len()
                )));
            }
            out
        }
        2 => decompress_kv3_buffer(2, blob_payload, blobs_total_bytes, "blobs")?,
        other => {
            return Err(Error::InvalidKv3(format!(
                "unsupported KV3 blob compression method {other}"
            )));
        }
    };

    let mut out_blobs = Vec::with_capacity(count_blobs);
    let mut off = 0usize;
    for sz in blob_sizes {
        out_blobs.push(all_blobs[off..off + sz].to_vec());
        off += sz;
    }
    Ok(out_blobs)
}

const MAX_KV3_DEPTH: usize = 64;
const MAX_KV3_NODES: usize = 500_000;

struct Kv3Reader<'a> {
    strings: &'a [String],
    obj_lens: &'a [u8],
    obj_pos: usize,
    obj_lens_inline_in_b4: bool,
    b1: &'a [u8],
    b1_pos: usize,
    b2: &'a [u8],
    b2_pos: usize,
    b4: &'a [u8],
    b4_pos: usize,
    b8: &'a [u8],
    b8_pos: usize,
    aux_b1: &'a [u8],
    aux_b1_pos: usize,
    aux_b2: &'a [u8],
    aux_b2_pos: usize,
    aux_b4: &'a [u8],
    aux_b4_pos: usize,
    aux_b8: &'a [u8],
    aux_b8_pos: usize,
    types: &'a [u8],
    ty_pos: usize,
    blobs: &'a [Vec<u8>],
    blob_pos: usize,
    depth: usize,
    nodes_seen: usize,
    string_bytes_seen: usize,
}

impl<'a> Kv3Reader<'a> {
    fn read_type(&mut self) -> Result<(u8, u8)> {
        if self.ty_pos >= self.types.len() {
            return Err(Error::InvalidKv3("unexpected EOF in types stream".into()));
        }
        let raw = self.types[self.ty_pos];
        self.ty_pos += 1;
        if (raw & 0x80) != 0 {
            if self.ty_pos >= self.types.len() {
                return Err(Error::InvalidKv3("unexpected EOF reading type flag".into()));
            }
            let flag = self.types[self.ty_pos];
            self.ty_pos += 1;
            Ok((raw & 0x7F, flag))
        } else {
            Ok((raw, 0))
        }
    }

    fn next_obj_len(&mut self) -> Result<usize> {
        if self.obj_lens_inline_in_b4 {
            return Ok(self.next_b4()? as usize);
        }
        let s = slice(self.obj_lens, self.obj_pos, 4)?;
        self.obj_pos += 4;
        Ok(u32::from_le_bytes(s.try_into().unwrap()) as usize)
    }

    fn next_b1(&mut self) -> Result<u8> {
        if self.b1_pos >= self.b1.len() {
            return Err(Error::InvalidKv3("EOF in b1 stream".into()));
        }
        let v = self.b1[self.b1_pos];
        self.b1_pos += 1;
        Ok(v)
    }

    fn next_b2(&mut self) -> Result<u16> {
        let s = slice(self.b2, self.b2_pos, 2)?;
        self.b2_pos += 2;
        Ok(u16::from_le_bytes(s.try_into().unwrap()))
    }

    fn next_b4(&mut self) -> Result<u32> {
        let s = slice(self.b4, self.b4_pos, 4)?;
        self.b4_pos += 4;
        Ok(u32::from_le_bytes(s.try_into().unwrap()))
    }

    fn next_b8(&mut self) -> Result<u64> {
        let s = slice(self.b8, self.b8_pos, 8)?;
        self.b8_pos += 8;
        Ok(u64::from_le_bytes(s.try_into().unwrap()))
    }

    fn next_aux_b1(&mut self) -> Result<u8> {
        if self.aux_b1_pos >= self.aux_b1.len() {
            return Err(Error::InvalidKv3("EOF in aux_b1 stream".into()));
        }
        let v = self.aux_b1[self.aux_b1_pos];
        self.aux_b1_pos += 1;
        Ok(v)
    }

    fn next_aux_b2(&mut self) -> Result<u16> {
        let s = slice(self.aux_b2, self.aux_b2_pos, 2)?;
        self.aux_b2_pos += 2;
        Ok(u16::from_le_bytes(s.try_into().unwrap()))
    }

    fn next_aux_b4(&mut self) -> Result<u32> {
        let s = slice(self.aux_b4, self.aux_b4_pos, 4)?;
        self.aux_b4_pos += 4;
        Ok(u32::from_le_bytes(s.try_into().unwrap()))
    }

    fn next_aux_b8(&mut self) -> Result<u64> {
        let s = slice(self.aux_b8, self.aux_b8_pos, 8)?;
        self.aux_b8_pos += 8;
        Ok(u64::from_le_bytes(s.try_into().unwrap()))
    }

    fn next_blob(&mut self) -> Result<Vec<u8>> {
        let blob = self
            .blobs
            .get(self.blob_pos)
            .ok_or_else(|| Error::InvalidKv3("EOF in KV3 binary blobs".into()))?;
        self.blob_pos += 1;
        Ok(blob.clone())
    }

    fn lookup_str(&mut self, idx: i32) -> Result<String> {
        if idx < 0 {
            return Ok(String::new());
        }
        let s = self
            .strings
            .get(idx as usize)
            .ok_or_else(|| Error::InvalidKv3(format!("string index {idx} out of range")))?;
        self.string_bytes_seen = self.string_bytes_seen.saturating_add(s.len());
        if self.string_bytes_seen > MAX_KV3_UNCOMP_BYTES {
            return Err(Error::InvalidKv3(format!(
                "KV3 AST cumulative materialized string bytes exceeds {MAX_KV3_UNCOMP_BYTES} cap"
            )));
        }
        Ok(s.clone())
    }

    fn read_node(&mut self, forced_type: Option<(u8, u8)>) -> Result<Kv3Node> {
        self.nodes_seen += 1;
        if self.nodes_seen > MAX_KV3_NODES {
            return Err(Error::InvalidKv3(format!(
                "KV3 AST exceeds {MAX_KV3_NODES} node cap"
            )));
        }
        if self.depth > MAX_KV3_DEPTH {
            return Err(Error::InvalidKv3(format!(
                "KV3 AST exceeds {MAX_KV3_DEPTH} nesting depth cap"
            )));
        }
        self.depth += 1;
        let res = self.read_node_inner(forced_type);
        self.depth -= 1;
        res
    }

    fn read_node_inner(&mut self, forced_type: Option<(u8, u8)>) -> Result<Kv3Node> {
        let (ty, flag) = match forced_type {
            Some(tf) => tf,
            None => self.read_type()?,
        };
        let value = match ty {
            TY_NULL => Kv3Value::Null,
            TY_BOOL => Kv3Value::Bool(self.next_b1()? != 0),
            TY_BOOL_TRUE => Kv3Value::Bool(true),
            TY_BOOL_FALSE => Kv3Value::Bool(false),
            TY_INT8 => Kv3Value::Int8(self.next_b1()? as i8),
            TY_UINT8 => Kv3Value::UInt8(self.next_b1()?),
            TY_INT16 => Kv3Value::Int16(self.next_b2()? as i16),
            TY_UINT16 => Kv3Value::UInt16(self.next_b2()?),
            TY_INT32 => Kv3Value::Int32(self.next_b4()? as i32),
            TY_INT32_ZERO => Kv3Value::Int32(0),
            TY_INT32_ONE => Kv3Value::Int32(1),
            TY_UINT32 => Kv3Value::UInt32(self.next_b4()?),
            TY_INT64 => Kv3Value::Int64(self.next_b8()? as i64),
            TY_INT64_ZERO => Kv3Value::Int64(0),
            TY_INT64_ONE => Kv3Value::Int64(1),
            TY_UINT64 => Kv3Value::UInt64(self.next_b8()?),
            TY_FLOAT => Kv3Value::Float(f32::from_bits(self.next_b4()?)),
            TY_DOUBLE => Kv3Value::Double(f64::from_bits(self.next_b8()?)),
            TY_DOUBLE_ZERO => Kv3Value::Double(0.0),
            TY_DOUBLE_ONE => Kv3Value::Double(1.0),
            TY_STRING => {
                let idx = self.next_b4()? as i32;
                Kv3Value::String(self.lookup_str(idx)?)
            }
            TY_BINARY_BLOB => Kv3Value::BinaryBlob(self.next_blob()?),
            TY_ARRAY => {
                let len = self.next_b4()? as usize;
                if len > MAX_KV3_NODES {
                    return Err(Error::InvalidKv3("KV3 array length exceeds node cap".into()));
                }
                let mut items = Vec::with_capacity(len.min(1024));
                for _ in 0..len {
                    items.push(self.read_node(None)?);
                }
                Kv3Value::Array(items)
            }
            TY_ARRAY_TYPED => {
                let len = self.next_b4()? as usize;
                if len > MAX_KV3_NODES {
                    return Err(Error::InvalidKv3("KV3 typed array length exceeds node cap".into()));
                }
                let elem_tf = self.read_type()?;
                let mut items = Vec::with_capacity(len.min(1024));
                for _ in 0..len {
                    items.push(self.read_node(Some(elem_tf))?);
                }
                Kv3Value::Array(items)
            }
            TY_ARRAY_TYPED_BYTE_LEN => {
                let len = self.next_b1()? as usize;
                let elem_tf = self.read_type()?;
                let mut items = Vec::with_capacity(len);
                for _ in 0..len {
                    items.push(self.read_node(Some(elem_tf))?);
                }
                Kv3Value::Array(items)
            }
            TY_ARRAY_TYPED_AUX => {
                let len = self.next_b1()? as usize;
                let (elem_ty, elem_flag) = self.read_type()?;
                self.nodes_seen = self.nodes_seen.saturating_add(len);
                if self.nodes_seen > MAX_KV3_NODES {
                    return Err(Error::InvalidKv3(format!(
                        "KV3 AST exceeds {MAX_KV3_NODES} node cap"
                    )));
                }
                let mut items = Vec::with_capacity(len);
                for _ in 0..len {
                    let v = match elem_ty {
                        TY_INT8 => Kv3Value::Int8(self.next_aux_b1()? as i8),
                        TY_UINT8 => Kv3Value::UInt8(self.next_aux_b1()?),
                        TY_INT16 => Kv3Value::Int16(self.next_aux_b2()? as i16),
                        TY_UINT16 => Kv3Value::UInt16(self.next_aux_b2()?),
                        TY_INT32 => Kv3Value::Int32(self.next_aux_b4()? as i32),
                        TY_UINT32 => Kv3Value::UInt32(self.next_aux_b4()?),
                        TY_FLOAT => Kv3Value::Float(f32::from_bits(self.next_aux_b4()?)),
                        TY_DOUBLE => Kv3Value::Double(f64::from_bits(self.next_aux_b8()?)),
                        TY_INT64 => Kv3Value::Int64(self.next_aux_b8()? as i64),
                        TY_UINT64 => Kv3Value::UInt64(self.next_aux_b8()?),
                        other => {
                            return Err(Error::InvalidKv3(format!(
                                "unsupported aux array element type 0x{other:02x}"
                            )));
                        }
                    };
                    items.push(Kv3Node {
                        flag: elem_flag,
                        value: v,
                    });
                }
                Kv3Value::Array(items)
            }
            TY_OBJECT => {
                let len = self.next_obj_len()?;
                if len > MAX_KV3_NODES {
                    return Err(Error::InvalidKv3("KV3 object length exceeds node cap".into()));
                }
                let mut entries = Vec::with_capacity(len.min(1024));
                for _ in 0..len {
                    let k_idx = self.next_b4()? as i32;
                    let key = self.lookup_str(k_idx)?;
                    let val = self.read_node(None)?;
                    entries.push((key, val));
                }
                Kv3Value::Object(entries)
            }
            other => {
                return Err(Error::InvalidKv3(format!(
                    "unsupported KV3 v5 value type 0x{other:02x}"
                )));
            }
        };
        Ok(Kv3Node { flag, value })
    }
}

#[derive(Default)]
struct Kv3Writer<'a> {
    strings: Vec<String>,
    str_map: HashMap<String, u32>,
    obj_lens: Vec<u32>,
    b1: Vec<u8>,
    b2: Vec<u16>,
    b4: Vec<u32>,
    b8: Vec<u64>,
    types: Vec<u8>,
    blobs: Vec<&'a [u8]>,
    blob_sizes: Vec<u32>,
    count_arrays: u32,
    count_array_elements: u32,
    count_nodes: u32,
}

impl<'a> Kv3Writer<'a> {
    fn intern(&mut self, s: &str) -> Result<u32> {
        if s.as_bytes().contains(&0) {
            return Err(Error::InvalidKv3("KV3 string contains NUL byte".into()));
        }
        if let Some(&idx) = self.str_map.get(s) {
            return Ok(idx);
        }
        let idx = u32::try_from(self.strings.len())
            .map_err(|_| Error::InvalidKv3("KV3 string index exceeds u32".into()))?;
        self.strings.push(s.to_string());
        self.str_map.insert(s.to_string(), idx);
        Ok(idx)
    }

    fn emit_type(&mut self, ty: u8, flag: u8) {
        if flag != 0 {
            self.types.push(ty | 0x80);
            self.types.push(flag);
        } else {
            self.types.push(ty);
        }
    }

    fn write_node(&mut self, node: &'a Kv3Node, suppress_type: bool) -> Result<()> {
        if !suppress_type {
            self.count_nodes = self
                .count_nodes
                .checked_add(1)
                .ok_or_else(|| Error::InvalidKv3("KV3 node count overflow".into()))?;
        }
        match &node.value {
            Kv3Value::Null => {
                if !suppress_type {
                    self.emit_type(TY_NULL, node.flag);
                }
            }
            Kv3Value::Bool(b) => {
                if !suppress_type {
                    self.emit_type(if *b { TY_BOOL_TRUE } else { TY_BOOL_FALSE }, node.flag);
                } else {
                    self.b1.push(u8::from(*b));
                }
            }
            Kv3Value::Int8(v) => {
                if !suppress_type {
                    self.emit_type(TY_INT8, node.flag);
                }
                self.b1.push(*v as u8);
            }
            Kv3Value::UInt8(v) => {
                if !suppress_type {
                    self.emit_type(TY_UINT8, node.flag);
                }
                self.b1.push(*v);
            }
            Kv3Value::Int16(v) => {
                if !suppress_type {
                    self.emit_type(TY_INT16, node.flag);
                }
                self.b2.push(*v as u16);
            }
            Kv3Value::UInt16(v) => {
                if !suppress_type {
                    self.emit_type(TY_UINT16, node.flag);
                }
                self.b2.push(*v);
            }
            Kv3Value::Int32(v) => {
                if !suppress_type {
                    self.emit_type(TY_INT32, node.flag);
                }
                self.b4.push(*v as u32);
            }
            Kv3Value::UInt32(v) => {
                if !suppress_type {
                    self.emit_type(TY_UINT32, node.flag);
                }
                self.b4.push(*v);
            }
            Kv3Value::Int64(v) => {
                if !suppress_type {
                    if *v == 0 {
                        self.emit_type(TY_INT64_ZERO, node.flag);
                        return Ok(());
                    } else if *v == 1 {
                        self.emit_type(TY_INT64_ONE, node.flag);
                        return Ok(());
                    }
                    self.emit_type(TY_INT64, node.flag);
                }
                self.b8.push(*v as u64);
            }
            Kv3Value::UInt64(v) => {
                if !suppress_type {
                    self.emit_type(TY_UINT64, node.flag);
                }
                self.b8.push(*v);
            }
            Kv3Value::Float(v) => {
                if !suppress_type {
                    self.emit_type(TY_FLOAT, node.flag);
                }
                self.b4.push(v.to_bits());
            }
            Kv3Value::Double(v) => {
                if !suppress_type {
                    if *v == 0.0 && v.is_sign_positive() {
                        self.emit_type(TY_DOUBLE_ZERO, node.flag);
                        return Ok(());
                    } else if *v == 1.0 {
                        self.emit_type(TY_DOUBLE_ONE, node.flag);
                        return Ok(());
                    }
                    self.emit_type(TY_DOUBLE, node.flag);
                }
                self.b8.push(v.to_bits());
            }
            Kv3Value::String(s) => {
                if !suppress_type {
                    self.emit_type(TY_STRING, node.flag);
                }
                if s.is_empty() {
                    self.b4.push(u32::MAX); // -1 = empty string in KV3
                } else {
                    let idx = self.intern(s)?;
                    self.b4.push(idx);
                }
            }
            Kv3Value::BinaryBlob(bytes) => {
                if !suppress_type {
                    self.emit_type(TY_BINARY_BLOB, node.flag);
                }
                let bsz = u32::try_from(bytes.len())
                    .map_err(|_| Error::InvalidKv3("KV3 binary blob exceeds 4 GiB".into()))?;
                self.blob_sizes.push(bsz);
                self.blobs.push(bytes.as_slice());
            }
            Kv3Value::Array(items) => {
                self.count_arrays = self
                    .count_arrays
                    .checked_add(1)
                    .ok_or_else(|| Error::InvalidKv3("KV3 array count overflow".into()))?;
                let items_len_u32 = u32::try_from(items.len())
                    .map_err(|_| Error::InvalidKv3("KV3 array length exceeds u32".into()))?;
                self.count_array_elements = self
                    .count_array_elements
                    .checked_add(items_len_u32)
                    .ok_or_else(|| Error::InvalidKv3("KV3 array element count overflow".into()))?;
                // Check if all elements share a uniform simple type so we can emit typed array
                // matching Valve's native `.vsndstck_c` / `.vsndevts_c` encoding.
                let uniform = uniform_element_type(items);
                if let Some((elem_ty, elem_flag)) = uniform
                    && items.len() <= u8::MAX as usize
                    && !suppress_type
                {
                    self.emit_type(TY_ARRAY_TYPED_BYTE_LEN, node.flag);
                    self.b1.push(items.len() as u8);
                    self.emit_type(elem_ty, elem_flag);
                    for item in items {
                        self.write_node(item, true)?;
                    }
                } else {
                    if !suppress_type {
                        self.emit_type(TY_ARRAY, node.flag);
                    }
                    self.b4.push(items_len_u32);
                    for item in items {
                        self.write_node(item, false)?;
                    }
                }
            }
            Kv3Value::Object(entries) => {
                if !suppress_type {
                    self.emit_type(TY_OBJECT, node.flag);
                }
                let entries_len_u32 = u32::try_from(entries.len())
                    .map_err(|_| Error::InvalidKv3("KV3 object length exceeds u32".into()))?;
                self.obj_lens.push(entries_len_u32);
                for (k, v) in entries {
                    let k_idx = self.intern(k)?;
                    self.b4.push(k_idx);
                    self.write_node(v, false)?;
                }
            }
        }
        Ok(())
    }
}

fn uniform_element_type(items: &[Kv3Node]) -> Option<(u8, u8)> {
    let first = items.first()?;
    let ty = match &first.value {
        Kv3Value::String(_) => TY_STRING,
        Kv3Value::Object(_) => TY_OBJECT,
        Kv3Value::Double(_) => TY_DOUBLE,
        Kv3Value::Float(_) => TY_FLOAT,
        Kv3Value::Int32(_) => TY_INT32,
        Kv3Value::UInt32(_) => TY_UINT32,
        Kv3Value::Int64(_) => TY_INT64,
        Kv3Value::UInt64(_) => TY_UINT64,
        _ => return None,
    };
    let flag = first.flag;
    let all_same = items.iter().all(|n| {
        n.flag == flag
            && matches!(
                (&n.value, ty),
                (Kv3Value::String(_), TY_STRING)
                    | (Kv3Value::Object(_), TY_OBJECT)
                    | (Kv3Value::Double(_), TY_DOUBLE)
                    | (Kv3Value::Float(_), TY_FLOAT)
                    | (Kv3Value::Int32(_), TY_INT32)
                    | (Kv3Value::UInt32(_), TY_UINT32)
                    | (Kv3Value::Int64(_), TY_INT64)
                    | (Kv3Value::UInt64(_), TY_UINT64)
            )
    });
    if all_same { Some((ty, flag)) } else { None }
}

fn slice(buf: &[u8], start: usize, len: usize) -> Result<&[u8]> {
    let end = start
        .checked_add(len)
        .ok_or_else(|| Error::InvalidKv3("slice overflow".into()))?;
    if end > buf.len() {
        return Err(Error::InvalidKv3(format!(
            "KV3 stream truncated: need [{start}..{end}], len={}",
            buf.len()
        )));
    }
    Ok(&buf[start..end])
}

fn align_up(n: usize, align: usize) -> usize {
    (n + (align - 1)) & !(align - 1)
}

fn pad_to(buf: &mut Vec<u8>, align: usize) {
    let target = align_up(buf.len(), align);
    buf.resize(target, 0);
}
