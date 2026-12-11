//! Source 2 Compiled Resource v12 (`_c`) container parser, `RERL` rewriter, and serializer.

use std::collections::HashMap;

use crate::hash::resource_id_hash;
use crate::kv3::Kv3V5Block;
use crate::vpk::normalize_path;
use crate::{Error, Result};

pub const RESOURCE_HEADER_VERSION: u16 = 12;
pub const MAX_VRF_BLOCKS: usize = 2048;
pub const MAX_RERL_ENTRIES: usize = 4096;

#[derive(Debug, Clone)]
pub struct RerEntry {
    pub resource_id: u64,
    pub path: String,
    pub flags: u32,
}

#[derive(Debug, Clone)]
pub struct VrfBlock {
    pub tag: [u8; 4],
    pub data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct VrfResource {
    pub header_version: u16,
    pub resource_version: u16,
    pub blocks: Vec<VrfBlock>,
    /// Streaming payload after `file_size` (e.g. `.vtex_c` GPU mips or `.vsnd_c` audio data).
    pub trailing_data: Vec<u8>,
}

impl VrfResource {
    pub fn parse(raw: &[u8]) -> Result<Self> {
        if raw.len() < 16 {
            return Err(Error::InvalidVrf("file shorter than 16-byte header".into()));
        }
        let file_size = u32::from_le_bytes(raw[0..4].try_into().unwrap()) as usize;
        let header_version = u16::from_le_bytes(raw[4..6].try_into().unwrap());
        let resource_version = u16::from_le_bytes(raw[6..8].try_into().unwrap());
        let block_offset = u32::from_le_bytes(raw[8..12].try_into().unwrap()) as usize;
        let block_count = u32::from_le_bytes(raw[12..16].try_into().unwrap()) as usize;

        if header_version != RESOURCE_HEADER_VERSION {
            return Err(Error::InvalidVrf(format!(
                "unsupported header version {header_version}, expected {RESOURCE_HEADER_VERSION}"
            )));
        }
        if file_size < 16 {
            return Err(Error::InvalidVrf(format!(
                "file_size {file_size} smaller than 16-byte header"
            )));
        }
        if file_size > raw.len() {
            return Err(Error::InvalidVrf(format!(
                "file_size {file_size} exceeds buffer length {}",
                raw.len()
            )));
        }

        if block_count > MAX_VRF_BLOCKS {
            return Err(Error::InvalidVrf(format!(
                "block_count {block_count} exceeds {MAX_VRF_BLOCKS} cap"
            )));
        }

        let table_start = 8usize
            .checked_add(block_offset)
            .ok_or_else(|| Error::InvalidVrf("block_offset overflow".into()))?;
        if block_count > 0 && table_start < 16 {
            return Err(Error::InvalidVrf(format!(
                "block table start {table_start} overlaps 16-byte VRF header"
            )));
        }
        let table_bytes = block_count
            .checked_mul(12)
            .ok_or_else(|| Error::InvalidVrf("block table size overflow".into()))?;
        let table_end = table_start
            .checked_add(table_bytes)
            .ok_or_else(|| Error::InvalidVrf("block table overflow".into()))?;
        if table_end > file_size {
            return Err(Error::InvalidVrf("block table exceeds file_size".into()));
        }

        // First pass: validate all block bounds, reject overlapping ranges and cumulative OOM bombs
        // before allocating any block payload buffers.
        let mut parsed_entries: Vec<([u8; 4], usize, usize)> = Vec::with_capacity(block_count);
        let mut non_empty_ranges: Vec<(usize, usize)> = Vec::with_capacity(block_count);
        let mut cumulative_bytes = 0usize;
        for i in 0..block_count {
            let entry_pos = table_start + i * 12;
            let mut tag = [0u8; 4];
            tag.copy_from_slice(&raw[entry_pos..entry_pos + 4]);
            let rel_off =
                u32::from_le_bytes(raw[entry_pos + 4..entry_pos + 8].try_into().unwrap()) as usize;
            let size =
                u32::from_le_bytes(raw[entry_pos + 8..entry_pos + 12].try_into().unwrap()) as usize;
            let abs_off = (entry_pos + 4)
                .checked_add(rel_off)
                .ok_or_else(|| Error::InvalidVrf("block abs_off overflow".into()))?;
            let abs_end = abs_off
                .checked_add(size)
                .ok_or_else(|| Error::InvalidVrf("block end overflow".into()))?;
            if abs_end > file_size {
                return Err(Error::InvalidVrf(format!(
                    "block {:?} [{abs_off}..{abs_end}] exceeds file_size {file_size}",
                    std::str::from_utf8(&tag).unwrap_or("????")
                )));
            }
            if size > 0 {
                if abs_off < table_end && abs_end > table_start {
                    return Err(Error::InvalidVrf(format!(
                        "block {:?} [{abs_off}..{abs_end}] overlaps VRF block table [{table_start}..{table_end}]",
                        std::str::from_utf8(&tag).unwrap_or("????")
                    )));
                }
                cumulative_bytes = cumulative_bytes
                    .checked_add(size)
                    .ok_or_else(|| Error::InvalidVrf("cumulative VRF block size overflow".into()))?;
                if cumulative_bytes > raw.len() {
                    return Err(Error::InvalidVrf(format!(
                        "cumulative VRF block bytes {cumulative_bytes} exceeds buffer length {}",
                        raw.len()
                    )));
                }
                non_empty_ranges.push((abs_off, abs_end));
            }
            parsed_entries.push((tag, abs_off, abs_end));
        }

        non_empty_ranges.sort_unstable();
        for pair in non_empty_ranges.windows(2) {
            if pair[0].1 > pair[1].0 {
                return Err(Error::InvalidVrf(format!(
                    "overlapping VRF block ranges [{}..{}] and [{}..{}]",
                    pair[0].0, pair[0].1, pair[1].0, pair[1].1
                )));
            }
        }

        let mut blocks = Vec::with_capacity(block_count);
        for (tag, abs_off, abs_end) in parsed_entries {
            blocks.push(VrfBlock {
                tag,
                data: raw[abs_off..abs_end].to_vec(),
            });
        }

        Ok(Self {
            header_version,
            resource_version,
            blocks,
            trailing_data: raw[file_size..].to_vec(),
        })
    }

    /// Parses all `RERL` (external resource reference list) blocks, if present.
    pub fn rerl_entries(&self) -> Result<Vec<RerEntry>> {
        let mut out = Vec::new();
        for blk in &self.blocks {
            if &blk.tag == b"RERL" {
                let entries = parse_rerl(&blk.data)?;
                if out.len().saturating_add(entries.len()) > MAX_RERL_ENTRIES {
                    return Err(Error::InvalidVrf(format!(
                        "total RERL entries exceed {MAX_RERL_ENTRIES} cap"
                    )));
                }
                out.extend(entries);
            }
        }
        Ok(out)
    }

    /// Rewrites external resource paths across `RERL` (recomputing `MurmurHash64B`
    /// with seed `0xEDABCDEF`) AND every KV3 v5 block (`MDAT`, `DATA`, `CTRL`, `RED2`, etc.).
    ///
    /// Keys in `path_map` must be lowercase forward-slash logical paths (without `_c`).
    /// Also matches keys with `_c` appended or Windows backslashes if a KV3 string uses them.
    pub fn rewrite_resource_paths(&mut self, path_map: &HashMap<String, String>) -> Result<usize> {
        if path_map.is_empty() {
            return Ok(0);
        }

        // Expand lookup table so both logical paths (`foo.vmat`) and compiled paths (`foo.vmat_c`)
        // rewrite cleanly in KV3 strings.
        let mut kv3_map = HashMap::with_capacity(path_map.len() * 2);
        for (old_k, new_v) in path_map {
            let old_norm = normalize_path(old_k);
            let new_norm = normalize_path(new_v);
            kv3_map.insert(old_norm.clone(), new_norm.clone());
            if !old_norm.ends_with("_c") && !new_norm.ends_with("_c") {
                kv3_map.insert(format!("{old_norm}_c"), format!("{new_norm}_c"));
            }
        }

        let mut total_changes = 0usize;

        for blk in &mut self.blocks {
            if &blk.tag == b"RERL" {
                let mut entries = parse_rerl(&blk.data)?;
                let mut changed = 0usize;
                for entry in &mut entries {
                    let norm = normalize_path(&entry.path);
                    if let Some(new_norm) = kv3_map.get(&norm) {
                        entry.path = new_norm.clone();
                        let hash_stem = new_norm.strip_suffix("_c").unwrap_or(new_norm);
                        entry.resource_id = resource_id_hash(hash_stem);
                        changed += 1;
                    }
                }
                if changed > 0 {
                    blk.data = serialize_rerl(&entries)?;
                    total_changes += changed;
                }
            } else if Kv3V5Block::is_kv3_v5(&blk.data) {
                let mut kv3 = Kv3V5Block::parse(&blk.data)?;
                let changed = kv3.rewrite_strings(&kv3_map)?;
                if changed > 0 {
                    blk.data = kv3.serialize()?;
                    total_changes += changed;
                }
            } else if crate::kv3_ast::Kv3Document::is_kv3_v4(&blk.data) {
                let mut doc = crate::kv3_ast::Kv3Document::parse(&blk.data)?;
                let changed = doc.rewrite_strings(&kv3_map)?;
                if changed > 0 {
                    blk.data = doc.serialize(true)?;
                    total_changes += changed;
                }
            }
        }

        Ok(total_changes)
    }

    /// Collects all string literals from every KV3 block (v5 or v4) with the given tag (e.g. `b"DATA"`).
    pub fn kv3_strings_in(&self, tag: &[u8; 4]) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for blk in &self.blocks {
            if &blk.tag == tag {
                if Kv3V5Block::is_kv3_v5(&blk.data) {
                    let kv3 = Kv3V5Block::parse(&blk.data)?;
                    out.extend(kv3.strings()?);
                } else if crate::kv3_ast::Kv3Document::is_kv3_v4(&blk.data) {
                    let doc = crate::kv3_ast::Kv3Document::parse(&blk.data)?;
                    out.extend(doc.collect_strings());
                }
            }
        }
        Ok(out)
    }

    /// Serializes the VRF resource back to bytes, preserving 16-byte block alignment
    /// and appending any streaming tail (`trailing_data`) after `file_size`.
    pub fn serialize(&self) -> Result<Vec<u8>> {
        let block_count = self.blocks.len();
        let table_start = 16usize; // block_offset = 8 (relative to offset 8 -> 16)
        let table_len = block_count * 12;
        let data_start = align_up(table_start + table_len, 16);

        let mut offsets = Vec::with_capacity(block_count);
        let mut cursor = data_start;
        for (idx, blk) in self.blocks.iter().enumerate() {
            if idx > 0 {
                cursor = align_up(cursor, 16);
            }
            offsets.push(cursor);
            cursor += blk.data.len();
        }
        let file_size = cursor;

        let file_size_u32 = u32::try_from(file_size)
            .map_err(|_| Error::InvalidVrf("serialized VRF exceeds 4 GiB".into()))?;
        let block_count_u32 = u32::try_from(block_count)
            .map_err(|_| Error::InvalidVrf("block count exceeds u32".into()))?;

        let mut out = Vec::with_capacity(file_size + self.trailing_data.len());
        out.extend_from_slice(&file_size_u32.to_le_bytes());
        out.extend_from_slice(&self.header_version.to_le_bytes());
        out.extend_from_slice(&self.resource_version.to_le_bytes());
        out.extend_from_slice(&8u32.to_le_bytes()); // block_offset relative to byte 8 -> 16
        out.extend_from_slice(&block_count_u32.to_le_bytes());

        for (i, blk) in self.blocks.iter().enumerate() {
            let entry_pos = table_start + i * 12;
            let rel_off = u32::try_from(offsets[i] - (entry_pos + 4))
                .map_err(|_| Error::InvalidVrf("block rel_off overflow".into()))?;
            let size = u32::try_from(blk.data.len())
                .map_err(|_| Error::InvalidVrf("block size overflow".into()))?;
            out.extend_from_slice(&blk.tag);
            out.extend_from_slice(&rel_off.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
        }

        for (i, blk) in self.blocks.iter().enumerate() {
            out.resize(offsets[i], 0);
            out.extend_from_slice(&blk.data);
        }

        debug_assert_eq!(out.len(), file_size);
        out.extend_from_slice(&self.trailing_data);
        Ok(out)
    }
}

pub fn parse_rerl(data: &[u8]) -> Result<Vec<RerEntry>> {
    const MAX_RERL_PATH_BYTES: usize = 512;
    const MAX_RERL_TOTAL_STRING_BYTES: usize = 2 * 1024 * 1024;
    if data.len() < 8 {
        return Err(Error::InvalidVrf("RERL block shorter than 8 bytes".into()));
    }
    let arr_rel = u32::from_le_bytes(data[0..4].try_into().unwrap()) as usize;
    let count = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
    if count > MAX_RERL_ENTRIES {
        return Err(Error::InvalidVrf(format!(
            "RERL entry count {count} exceeds {MAX_RERL_ENTRIES} cap"
        )));
    }
    if count > 0 && arr_rel < 8 {
        return Err(Error::InvalidVrf(format!(
            "RERL array offset {arr_rel} overlaps 8-byte header"
        )));
    }
    let arr_bytes = count
        .checked_mul(16)
        .ok_or_else(|| Error::InvalidVrf("RERL size overflow".into()))?;
    let arr_end = arr_rel
        .checked_add(arr_bytes)
        .ok_or_else(|| Error::InvalidVrf("RERL array overflow".into()))?;
    if arr_end > data.len() {
        return Err(Error::InvalidVrf("RERL array exceeds block size".into()));
    }

    let mut out = Vec::with_capacity(count);
    let mut total_str_bytes = 0usize;
    for i in 0..count {
        let rec_off = arr_rel + i * 16;
        let resource_id = u64::from_le_bytes(data[rec_off..rec_off + 8].try_into().unwrap());
        let str_rel =
            u32::from_le_bytes(data[rec_off + 8..rec_off + 12].try_into().unwrap()) as usize;
        let flags = u32::from_le_bytes(data[rec_off + 12..rec_off + 16].try_into().unwrap());

        let str_abs = (rec_off + 8)
            .checked_add(str_rel)
            .ok_or_else(|| Error::InvalidVrf("RERL string offset overflow".into()))?;
        if str_abs >= data.len() {
            return Err(Error::InvalidVrf("RERL string offset out of bounds".into()));
        }
        let max_end = str_abs.saturating_add(MAX_RERL_PATH_BYTES + 1).min(data.len());
        let mut end = str_abs;
        while end < max_end && data[end] != 0 {
            end += 1;
        }
        if end >= data.len() {
            return Err(Error::InvalidVrf("unterminated RERL string".into()));
        }
        if data[end] != 0 {
            return Err(Error::InvalidVrf(format!(
                "RERL string exceeds {MAX_RERL_PATH_BYTES}-byte path cap"
            )));
        }
        let str_len = end - str_abs;
        total_str_bytes = total_str_bytes.saturating_add(str_len);
        if total_str_bytes > MAX_RERL_TOTAL_STRING_BYTES {
            return Err(Error::InvalidVrf(format!(
                "RERL cumulative string bytes exceed {MAX_RERL_TOTAL_STRING_BYTES} cap"
            )));
        }
        let path = String::from_utf8_lossy(&data[str_abs..end]).into_owned();
        out.push(RerEntry {
            resource_id,
            path,
            flags,
        });
    }
    Ok(out)
}

pub fn serialize_rerl(entries: &[RerEntry]) -> Result<Vec<u8>> {
    let arr_rel = 8usize;
    let count = u32::try_from(entries.len())
        .map_err(|_| Error::InvalidVrf("RERL entry count exceeds u32".into()))?;
    let strings_start = arr_rel + entries.len() * 16;

    let mut string_blob = Vec::new();
    let mut str_offsets = Vec::with_capacity(entries.len());
    for entry in entries {
        if entry.path.as_bytes().contains(&0) {
            return Err(Error::InvalidVrf("RERL path contains NUL byte".into()));
        }
        str_offsets.push(strings_start + string_blob.len());
        string_blob.extend_from_slice(entry.path.as_bytes());
        string_blob.push(0);
    }

    let mut out = Vec::with_capacity(strings_start + string_blob.len());
    out.extend_from_slice(&(arr_rel as u32).to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());

    for (i, entry) in entries.iter().enumerate() {
        let rec_off = arr_rel + i * 16;
        let str_rel = u32::try_from(str_offsets[i] - (rec_off + 8))
            .map_err(|_| Error::InvalidVrf("RERL str_rel overflow".into()))?;
        out.extend_from_slice(&entry.resource_id.to_le_bytes());
        out.extend_from_slice(&str_rel.to_le_bytes());
        out.extend_from_slice(&entry.flags.to_le_bytes());
    }
    out.extend_from_slice(&string_blob);
    Ok(out)
}

/// Returns `true` when `raw` begins with a valid Source 2 VRF v12 16-byte header
/// whose `file_size` lies within `[16 ..= raw.len()]`.
pub fn is_vrf_v12(raw: &[u8]) -> bool {
    if raw.len() < 16 {
        return false;
    }
    let file_size = u32::from_le_bytes(raw[0..4].try_into().unwrap()) as usize;
    let header_version = u16::from_le_bytes(raw[4..6].try_into().unwrap());
    header_version == RESOURCE_HEADER_VERSION && file_size >= 16 && file_size <= raw.len()
}

/// Pads a Source 2 VRF v12 resource's `file_size` header (`bytes[0..4]`) up to a 256-byte
/// boundary by inserting `0..=255` zero bytes immediately before any streaming `trailing_data`
/// (e.g. `.vtex_c` GPU mips or `.vsnd_c` audio payload).
///
/// Guarantees `out[0] == 0x00` while preserving every internal VRF block descriptor offset/size
/// and keeping `trailing_data` positioned at exact byte offset `header.file_size`. This enables
/// VPK v2 `preload_bytes = 1` (`[0x00]`) on virtual hero chunk slots, which causes Deadlock's
/// `CPackedStore::MapFile` to bypass `CreateFileMappingA`/`MapViewOfFile` and use direct
/// non-cached `ReadFile` on Windows WinFsp (preventing permanent stale page-table mappings).
pub fn align_vrf_file_size_256(raw: &[u8]) -> Result<Vec<u8>> {
    if raw.len() < 16 {
        return Err(Error::InvalidVrf("file shorter than 16-byte header".into()));
    }
    let file_size = u32::from_le_bytes(raw[0..4].try_into().unwrap()) as usize;
    let header_version = u16::from_le_bytes(raw[4..6].try_into().unwrap());
    if header_version != RESOURCE_HEADER_VERSION {
        return Err(Error::InvalidVrf(format!(
            "unsupported header version {header_version}, expected {RESOURCE_HEADER_VERSION}"
        )));
    }
    if file_size < 16 || file_size > raw.len() {
        return Err(Error::InvalidVrf(format!(
            "invalid VRF file_size {file_size} for buffer length {}",
            raw.len()
        )));
    }
    let rem = file_size & 0xFF;
    if rem == 0 {
        return Ok(raw.to_vec());
    }
    let pad = 256 - rem;
    let new_file_size = file_size
        .checked_add(pad)
        .ok_or_else(|| Error::InvalidVrf("aligned file_size overflow".into()))?;
    let new_file_size_u32 = u32::try_from(new_file_size)
        .map_err(|_| Error::InvalidVrf("aligned file_size exceeds u32".into()))?;
    let mut out = Vec::with_capacity(raw.len() + pad);
    out.extend_from_slice(&new_file_size_u32.to_le_bytes());
    out.extend_from_slice(&raw[4..file_size]);
    out.resize(new_file_size, 0);
    out.extend_from_slice(&raw[file_size..]);
    debug_assert_eq!(out[0], 0);
    Ok(out)
}

fn align_up(n: usize, align: usize) -> usize {
    (n + (align - 1)) & !(align - 1)
}
