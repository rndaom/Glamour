//! Full Source 2 KV3 v5 (`\x053VK`) AST parser and serializer.
//!
//! Used to programmatically inspect and patch `.vsndstck_c`, `.vsndevts_c`,
//! `.vmat_c`, `.vmdl_c` (`MDAT`), and `.vdata_c` blocks without `resourcecompiler.exe`.

use std::collections::HashMap;

use crate::kv3::{KV3_V5_HEADER_SIZE, KV3_V5_MAGIC, Kv3V5Block};
use crate::{Error, Result};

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
    BinaryBlob(usize),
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
}

#[derive(Debug, Clone)]
pub struct Kv3Document {
    pub format_guid: [u8; 16],
    pub comp_method: u32,
    pub root: Kv3Node,
}

impl Kv3Document {
    pub fn parse(raw: &[u8]) -> Result<Self> {
        let blk = Kv3V5Block::parse(raw)?;
        let (strings, aux_b1_bytes) = blk.split_strings_and_aux()?;
        let b2 = blk.decompress_b2()?;

        let h = |off: usize| u32::from_le_bytes(blk.header[off..off + 4].try_into().unwrap()) as usize;
        let count_blobs = h(56);

        let types_len = h(40);
        let b1c = h(88);
        let b2c = h(92);
        let b4c = h(96);
        let b8c = h(100);
        let count_objs = h(108);

        // Slice b1 auxiliary buffers (values after the string count u32 in b1_ints and b1_doubles).
        let b1_ints_start = align_up(blk.str_bytes_len, 4);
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

        // Slice b2 streams: obj_lens -> bytes1 -> align2 bytes2 -> align4 bytes4 -> align8 bytes8 -> types -> end marker.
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

        let mut reader = Kv3Reader {
            strings: &strings,
            obj_lens: obj_lens_bytes,
            obj_pos: 0,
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
            aux_b4: aux_ints_bytes,
            aux_b4_pos: 0,
            aux_b8: aux_doubles_bytes,
            aux_b8_pos: 0,
            types,
            ty_pos: 0,
            blob_sizes: blob_sizes_bytes,
            blob_pos: 0,
            depth: 0,
            nodes_seen: 0,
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

    /// Serializes back to a valid KV3 v5 binary block (using uncompressed `comp=0` or LZ4 `comp=1`).
    pub fn serialize(&self, use_lz4: bool) -> Result<Vec<u8>> {
        let mut w = Kv3Writer::default();
        w.write_node(&self.root, false)?;

        // Build b1: null-terminated strings + pad4 + num_strings u32
        let mut b1 = Vec::new();
        for s in &w.strings {
            b1.extend_from_slice(s.as_bytes());
            b1.push(0);
        }
        let str_bytes_len = b1.len();
        pad_to(&mut b1, 4);
        b1.extend_from_slice(&(w.strings.len() as u32).to_le_bytes());

        // Build b2: obj_lens -> bytes1 -> align2 bytes2 -> align4 bytes4 -> align8 bytes8 -> types -> end marker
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
        b2.extend_from_slice(&KV3_END_MARKER.to_le_bytes());

        let (comp_method, frame_size_u16, b1_stored, b2_stored, b1_c_hdr, b2_c_hdr) = if use_lz4 {
            let c1 = lz4_flex::block::compress(&b1);
            let c2 = lz4_flex::block::compress(&b2);
            let c1_len = c1.len() as u32;
            let c2_len = c2.len() as u32;
            (1u32, 16384u16, c1, c2, c1_len, c2_len)
        } else {
            (0u32, 0u16, b1.clone(), b2.clone(), 0u32, 0u32)
        };

        let uncomp_total = (b1.len() + b2.len()) as u32;
        let comp_total = if comp_method == 0 {
            uncomp_total
        } else {
            b1_c_hdr + b2_c_hdr
        };

        let count_objects = w.obj_lens.len() as u32;
        let count_arrays = w.count_arrays;
        let count_types = w.types.len() as u32;
        let count_nodes = w.count_nodes;

        let mut hdr = Vec::with_capacity(KV3_V5_HEADER_SIZE);
        hdr.extend_from_slice(&KV3_V5_MAGIC);
        hdr.extend_from_slice(&self.format_guid);
        hdr.extend_from_slice(&comp_method.to_le_bytes());
        hdr.extend_from_slice(&0u16.to_le_bytes()); // comp_dict_id
        hdr.extend_from_slice(&frame_size_u16.to_le_bytes());
        hdr.extend_from_slice(&(str_bytes_len as u32).to_le_bytes());
        hdr.extend_from_slice(&1u32.to_le_bytes()); // count_ints_b1 = 1 (num_strings)
        hdr.extend_from_slice(&0u32.to_le_bytes()); // count_doubles_b1 = 0
        hdr.extend_from_slice(&count_types.to_le_bytes());
        hdr.extend_from_slice(&(count_objects.min(0xFFFF) as u16).to_le_bytes());
        hdr.extend_from_slice(&(count_arrays.min(0xFFFF) as u16).to_le_bytes());
        hdr.extend_from_slice(&uncomp_total.to_le_bytes());
        hdr.extend_from_slice(&comp_total.to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes()); // count_blobs
        hdr.extend_from_slice(&0u32.to_le_bytes()); // blobs_bytes
        hdr.extend_from_slice(&0u32.to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes());
        hdr.extend_from_slice(&(b1.len() as u32).to_le_bytes());
        hdr.extend_from_slice(&b1_c_hdr.to_le_bytes());
        hdr.extend_from_slice(&(b2.len() as u32).to_le_bytes());
        hdr.extend_from_slice(&b2_c_hdr.to_le_bytes());
        hdr.extend_from_slice(&(w.b1.len() as u32).to_le_bytes());
        hdr.extend_from_slice(&(w.b2.len() as u32).to_le_bytes());
        hdr.extend_from_slice(&(w.b4.len() as u32).to_le_bytes());
        hdr.extend_from_slice(&(w.b8.len() as u32).to_le_bytes());
        hdr.extend_from_slice(&count_nodes.to_le_bytes());
        hdr.extend_from_slice(&count_objects.to_le_bytes());
        hdr.extend_from_slice(&count_arrays.to_le_bytes());
        hdr.extend_from_slice(&w.count_array_elements.to_le_bytes());
        debug_assert_eq!(hdr.len(), KV3_V5_HEADER_SIZE);

        let mut out = Vec::with_capacity(hdr.len() + b1_stored.len() + b2_stored.len());
        out.extend_from_slice(&hdr);
        out.extend_from_slice(&b1_stored);
        out.extend_from_slice(&b2_stored);
        Ok(out)
    }
}

const MAX_KV3_DEPTH: usize = 64;
const MAX_KV3_NODES: usize = 500_000;

struct Kv3Reader<'a> {
    strings: &'a [String],
    obj_lens: &'a [u8],
    obj_pos: usize,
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
    aux_b4: &'a [u8],
    aux_b4_pos: usize,
    aux_b8: &'a [u8],
    aux_b8_pos: usize,
    types: &'a [u8],
    ty_pos: usize,
    blob_sizes: &'a [u8],
    blob_pos: usize,
    depth: usize,
    nodes_seen: usize,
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

    fn next_blob_size(&mut self) -> Result<usize> {
        let s = slice(self.blob_sizes, self.blob_pos, 4)?;
        self.blob_pos += 4;
        Ok(u32::from_le_bytes(s.try_into().unwrap()) as usize)
    }

    fn lookup_str(&self, idx: i32) -> Result<String> {
        if idx < 0 {
            return Ok(String::new());
        }
        self.strings
            .get(idx as usize)
            .cloned()
            .ok_or_else(|| Error::InvalidKv3(format!("string index {idx} out of range")))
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
            TY_BINARY_BLOB => Kv3Value::BinaryBlob(self.next_blob_size()?),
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
                let mut items = Vec::with_capacity(len);
                for _ in 0..len {
                    let v = match elem_ty {
                        TY_INT8 => Kv3Value::Int8(self.next_aux_b1()? as i8),
                        TY_UINT8 => Kv3Value::UInt8(self.next_aux_b1()?),
                        TY_INT16 => Kv3Value::Int16(self.next_b2()? as i16),
                        TY_UINT16 => Kv3Value::UInt16(self.next_b2()?),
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
struct Kv3Writer {
    strings: Vec<String>,
    str_map: HashMap<String, u32>,
    obj_lens: Vec<u32>,
    b1: Vec<u8>,
    b2: Vec<u16>,
    b4: Vec<u32>,
    b8: Vec<u64>,
    types: Vec<u8>,
    count_arrays: u32,
    count_array_elements: u32,
    count_nodes: u32,
}

impl Kv3Writer {
    fn intern(&mut self, s: &str) -> u32 {
        if let Some(&idx) = self.str_map.get(s) {
            return idx;
        }
        let idx = self.strings.len() as u32;
        self.strings.push(s.to_string());
        self.str_map.insert(s.to_string(), idx);
        idx
    }

    fn emit_type(&mut self, ty: u8, flag: u8) {
        if flag != 0 {
            self.types.push(ty | 0x80);
            self.types.push(flag);
        } else {
            self.types.push(ty);
        }
    }

    fn write_node(&mut self, node: &Kv3Node, suppress_type: bool) -> Result<()> {
        if !suppress_type {
            self.count_nodes += 1;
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
                    let idx = self.intern(s);
                    self.b4.push(idx);
                }
            }
            Kv3Value::BinaryBlob(_) => {
                return Err(Error::InvalidKv3(
                    "serializing KV3 blocks with binary blobs is not implemented".into(),
                ));
            }
            Kv3Value::Array(items) => {
                self.count_arrays += 1;
                self.count_array_elements += items.len() as u32;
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
                    self.b4.push(items.len() as u32);
                    for item in items {
                        self.write_node(item, false)?;
                    }
                }
            }
            Kv3Value::Object(entries) => {
                if !suppress_type {
                    self.emit_type(TY_OBJECT, node.flag);
                }
                self.obj_lens.push(entries.len() as u32);
                for (k, v) in entries {
                    let k_idx = self.intern(k);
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
