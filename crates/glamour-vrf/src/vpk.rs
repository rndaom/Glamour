//! Valve Packfile (VPK v1/v2) reader and virtual-directory writer.
//!
//! Virtual VPK directories emit VPK v2 with `ArchiveMD5SectionSize = 0` and
//! `PreloadBytes = 0`, which Deadlock's `CPackedStore` accepts without CRC32 or
//! chunk MD5 verification.

use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::{Error, Result};

pub const VPK_SIGNATURE: u32 = 0x55AA_1234;
pub const VPK_INLINE_ARCHIVE: u16 = 0x7FFF;
pub const VPK_TERMINATOR: u16 = 0xFFFF;
pub const MAX_UNTRUSTED_VPK_BYTES: usize = 160 * 1024 * 1024;
pub const MAX_UNTRUSTED_VPK_ENTRIES: usize = 4096;
pub const MAX_SINGLE_ENTRY_BYTES: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct VpkEntry {
    pub path: String,
    pub crc32: u32,
    pub archive_index: u16,
    pub entry_offset: u32,
    pub entry_length: u32,
    pub preload: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct VpkArchive {
    pub dir_path: PathBuf,
    pub version: u32,
    pub tree_end: u64,
    /// Optional upper byte limit for VPK v2 inline data reads (`tree_end + data_size`).
    pub data_limit: Option<u64>,
    pub entries: BTreeMap<String, VpkEntry>,
}

impl VpkArchive {
    /// Opens and indexes a `_dir.vpk` (or single-file `.vpk`) archive.
    pub fn open(dir_path: impl AsRef<Path>) -> Result<Self> {
        let dir_path = dir_path.as_ref().to_path_buf();
        let data = std::fs::read(&dir_path)?;
        if data.len() < 12 {
            return Err(Error::InvalidVpk("file shorter than 12-byte header".into()));
        }

        let sig = u32::from_le_bytes(data[0..4].try_into().unwrap());
        if sig != VPK_SIGNATURE {
            return Err(Error::InvalidVpk(format!(
                "bad signature 0x{sig:08x}, expected 0x{VPK_SIGNATURE:08x}"
            )));
        }
        let version = u32::from_le_bytes(data[4..8].try_into().unwrap());
        let tree_size = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;

        let hdr_size = match version {
            1 => 12usize,
            2 => 28usize,
            v => return Err(Error::InvalidVpk(format!("unsupported VPK version {v}"))),
        };
        let tree_end_usize = hdr_size
            .checked_add(tree_size)
            .ok_or_else(|| Error::InvalidVpk("tree_size overflow".into()))?;
        if data.len() < tree_end_usize {
            return Err(Error::InvalidVpk("truncated directory tree".into()));
        }

        let tree_end = tree_end_usize as u64;
        let data_limit = if version == 2 {
            let data_size = u32::from_le_bytes(data[12..16].try_into().unwrap()) as u64;
            let lim = tree_end
                .checked_add(data_size)
                .ok_or_else(|| Error::InvalidVpk("VPK v2 data_size overflow".into()))?;
            if lim > data.len() as u64 {
                return Err(Error::InvalidVpk(format!(
                    "VPK v2 data section end {lim} exceeds file length {}",
                    data.len()
                )));
            }
            Some(lim)
        } else {
            None
        };
        let tree = &data[hdr_size..tree_end_usize];
        let mut cursor = 0usize;
        let mut entries = BTreeMap::new();

        loop {
            let ext = read_cstr(tree, &mut cursor)?;
            if ext.is_empty() {
                break;
            }
            loop {
                let dir = read_cstr(tree, &mut cursor)?;
                if dir.is_empty() {
                    break;
                }
                loop {
                    let name = read_cstr(tree, &mut cursor)?;
                    if name.is_empty() {
                        break;
                    }
                    if cursor + 18 > tree.len() {
                        return Err(Error::InvalidVpk("truncated directory entry".into()));
                    }
                    let crc32 = u32::from_le_bytes(tree[cursor..cursor + 4].try_into().unwrap());
                    let preload_len =
                        u16::from_le_bytes(tree[cursor + 4..cursor + 6].try_into().unwrap())
                            as usize;
                    let archive_index =
                        u16::from_le_bytes(tree[cursor + 6..cursor + 8].try_into().unwrap());
                    let entry_offset =
                        u32::from_le_bytes(tree[cursor + 8..cursor + 12].try_into().unwrap());
                    let entry_length =
                        u32::from_le_bytes(tree[cursor + 12..cursor + 16].try_into().unwrap());
                    let term =
                        u16::from_le_bytes(tree[cursor + 16..cursor + 18].try_into().unwrap());
                    cursor += 18;
                    if term != VPK_TERMINATOR {
                        return Err(Error::InvalidVpk(format!(
                            "bad entry terminator 0x{term:04x}"
                        )));
                    }
                    if cursor + preload_len > tree.len() {
                        return Err(Error::InvalidVpk("truncated preload bytes".into()));
                    }
                    let preload = tree[cursor..cursor + preload_len].to_vec();
                    cursor += preload_len;

                    let full = format_vpk_path(&dir, &name, &ext);
                    entries.insert(
                        full.clone(),
                        VpkEntry {
                            path: full,
                            crc32,
                            archive_index,
                            entry_offset,
                            entry_length,
                            preload,
                        },
                    );
                }
            }
        }

        Ok(Self {
            dir_path,
            version,
            tree_end,
            data_limit,
            entries,
        })
    }

    /// Index an already verified inline blob without copying the payload into each entry.
    pub fn inline_index(path: &Path, data: &[u8]) -> Result<Self> {
        let (version, tree_end, limit, entries) = parse_vpk_header_and_tree(data)?;
        if entries.values().any(|e| e.archive_index != VPK_INLINE_ARCHIVE) {
            return Err(Error::InvalidVpk("expected an inline archive".into()));
        }
        Ok(Self {
            dir_path: path.into(),
            version,
            tree_end: tree_end as u64,
            data_limit: Some(limit as u64),
            entries,
        })
    }

    /// Opens and indexes a `_dir.vpk` (or single-file `.vpk`) archive from in-memory bytes,
    /// materializing inline (`0x7FFF`) entry payloads into `entry.preload` so `read_entry`
    /// requires no disk I/O while preserving external chunk descriptors verbatim.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        let (version, tree_end_usize, data_limit, mut entries) = parse_vpk_header_and_tree(&bytes)?;
        let mut inline_ranges: Vec<(usize, usize)> = Vec::new();
        let mut cumulative_inline = 0usize;
        for (path, entry) in &entries {
            if entry.archive_index == VPK_INLINE_ARCHIVE && entry.entry_length > 0 {
                let total_len = entry
                    .preload
                    .len()
                    .checked_add(entry.entry_length as usize)
                    .ok_or_else(|| Error::InvalidVpk("entry length overflow".into()))?;
                if total_len > MAX_SINGLE_ENTRY_BYTES {
                    return Err(Error::InvalidVpk(format!(
                        "entry '{path}' length {total_len} exceeds {MAX_SINGLE_ENTRY_BYTES} cap"
                    )));
                }
                let data_start = tree_end_usize
                    .checked_add(entry.entry_offset as usize)
                    .ok_or_else(|| Error::InvalidVpk("inline offset overflow".into()))?;
                let data_end = data_start
                    .checked_add(entry.entry_length as usize)
                    .ok_or_else(|| Error::InvalidVpk("inline end overflow".into()))?;
                if data_end > data_limit {
                    return Err(Error::InvalidVpk(format!(
                        "inline entry '{path}' range [{data_start}..{data_end}] exceeds data section limit {data_limit}"
                    )));
                }
                cumulative_inline = cumulative_inline
                    .checked_add(entry.entry_length as usize)
                    .ok_or_else(|| Error::InvalidVpk("cumulative inline bytes overflow".into()))?;
                if cumulative_inline > data_limit.saturating_sub(tree_end_usize) {
                    return Err(Error::InvalidVpk(
                        "inline VPK entries exceed available data section size".into(),
                    ));
                }
                inline_ranges.push((data_start, data_end));
            }
        }
        inline_ranges.sort_unstable();
        for pair in inline_ranges.windows(2) {
            if pair[0].1 > pair[1].0 {
                return Err(Error::InvalidVpk(format!(
                    "in-memory VPK has overlapping inline entry ranges [{}..{}] and [{}..{}]",
                    pair[0].0, pair[0].1, pair[1].0, pair[1].1
                )));
            }
        }
        for entry in entries.values_mut() {
            if entry.archive_index == VPK_INLINE_ARCHIVE && entry.entry_length > 0 {
                let data_start = tree_end_usize + entry.entry_offset as usize;
                let data_end = data_start + entry.entry_length as usize;
                entry.preload.reserve(entry.entry_length as usize);
                entry.preload.extend_from_slice(&bytes[data_start..data_end]);
                entry.entry_offset = 0;
                entry.entry_length = 0;
            }
        }
        Ok(Self {
            dir_path: PathBuf::new(),
            version,
            tree_end: tree_end_usize as u64,
            data_limit: Some(data_limit as u64),
            entries,
        })
    }

    /// Opens an untrusted peer VPK slice from disk via a single bounded read (no metadata TOCTOU),
    /// strictly enforcing inline-only entries (`0x7FFF`), file size cap, raw entry count cap,
    /// non-overlapping inline ranges, cumulative byte cap, VPK v2 `data_size` bounds, and path hygiene.
    pub fn open_untrusted_inline(dir_path: impl AsRef<Path>, max_bytes: usize) -> Result<Self> {
        let dir_path = dir_path.as_ref();
        let f = File::open(dir_path)?;
        let mut bytes = Vec::new();
        let cap = (max_bytes as u64).saturating_add(1);
        f.take(cap).read_to_end(&mut bytes)?;
        if bytes.len() > max_bytes {
            return Err(Error::InvalidVpk(format!(
                "untrusted VPK size exceeds {max_bytes} byte cap"
            )));
        }
        parse_untrusted_inline_bytes(&bytes, max_bytes, dir_path.to_path_buf())
    }

    /// Parses an untrusted peer VPK slice directly from in-memory bytes without touching disk,
    /// strictly enforcing all untrusted inline VPK invariants.
    pub fn open_untrusted_inline_from_bytes(bytes: Vec<u8>, max_bytes: usize) -> Result<Self> {
        Self::open_untrusted_inline_from_slice(&bytes, max_bytes)
    }

    /// Keeps the original buffer available for persistence after validation.
    pub fn open_untrusted_inline_from_slice(bytes: &[u8], max_bytes: usize) -> Result<Self> {
        if bytes.len() > max_bytes {
            return Err(Error::InvalidVpk(format!(
                "untrusted VPK size {} exceeds {max_bytes} byte cap",
                bytes.len()
            )));
        }
        parse_untrusted_inline_bytes(bytes, max_bytes, PathBuf::new())
    }

    pub fn contains(&self, path: &str) -> bool {
        self.entries.contains_key(&normalize_path(path))
    }

    pub fn get(&self, path: &str) -> Option<&VpkEntry> {
        self.entries.get(&normalize_path(path))
    }

    /// Reads the complete bytes (preload + archive payload) of a VPK entry.
    pub fn read_entry(&self, path: &str) -> Result<Vec<u8>> {
        self.read_entry_cached(path, &mut BTreeMap::new())
    }

    /// Keep one file handle per archive index across streaming reads.
    pub fn read_entry_cached(&self, path: &str, handles: &mut BTreeMap<u16, File>) -> Result<Vec<u8>> {
        let key = normalize_path(path);
        let entry = self
            .entries
            .get(&key)
            .ok_or_else(|| Error::EntryNotFound(key.clone()))?;

        let total_len = entry
            .preload
            .len()
            .checked_add(entry.entry_length as usize)
            .ok_or_else(|| Error::InvalidVpk("entry length overflow".into()))?;
        if total_len > MAX_SINGLE_ENTRY_BYTES {
            return Err(Error::InvalidVpk(format!(
                "entry '{key}' length {total_len} exceeds {MAX_SINGLE_ENTRY_BYTES} cap"
            )));
        }

        if entry.entry_length == 0 {
            return Ok(entry.preload.clone());
        }

        let (file_path, read_offset) = if entry.archive_index == VPK_INLINE_ARCHIVE {
            if self.dir_path.as_os_str().is_empty() {
                return Err(Error::InvalidVpk(format!(
                    "in-memory VPK missing inline payload for '{key}'"
                )));
            }
            let off = self
                .tree_end
                .checked_add(entry.entry_offset as u64)
                .ok_or_else(|| Error::InvalidVpk("inline read offset overflow".into()))?;
            (self.dir_path.clone(), off)
        } else {
            let chunk_path = chunk_file_path(&self.dir_path, entry.archive_index)?;
            (chunk_path, entry.entry_offset as u64)
        };

        let f = match handles.entry(entry.archive_index) {
            std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::btree_map::Entry::Vacant(e) => e.insert(File::open(file_path)?),
        };
        let file_len = f.metadata()?.len();
        let read_end = read_offset
            .checked_add(entry.entry_length as u64)
            .ok_or_else(|| Error::InvalidVpk("entry read end overflow".into()))?;
        if read_end > file_len {
            return Err(Error::InvalidVpk(format!(
                "entry '{key}' read range [{read_offset}..{read_end}] exceeds file length {file_len}"
            )));
        }
        if entry.archive_index == VPK_INLINE_ARCHIVE
            && let Some(lim) = self.data_limit
            && read_end > lim
        {
            return Err(Error::InvalidVpk(format!(
                "entry '{key}' read range [{read_offset}..{read_end}] exceeds VPK v2 data section limit {lim}"
            )));
        }

        let mut out = Vec::with_capacity(total_len);
        out.extend_from_slice(&entry.preload);
        f.seek(SeekFrom::Start(read_offset))?;
        let start = out.len();
        out.resize(start + entry.entry_length as usize, 0);
        f.read_exact(&mut out[start..])?;

        Ok(out)
    }
}

/// Entry descriptor used when building a virtual or static VPK v2 `_dir.vpk`.
#[derive(Debug, Clone)]
pub struct VpkDirSpec {
    pub path: String,
    pub crc32: u32,
    pub archive_index: u16,
    pub entry_offset: u32,
    pub entry_length: u32,
}

type DirTree<'a> = BTreeMap<String, BTreeMap<String, Vec<(String, &'a VpkDirSpec)>>>;

/// Builds a VPK v2 `_dir.vpk` binary with `ArchiveMD5SectionSize = 0`, `PreloadBytes = 0`,
/// and optional inline payload (`archive_index == 0x7FFF`).
pub fn build_vpk_v2_dir(entries: &[VpkDirSpec], inline_data: &[u8]) -> Result<Vec<u8>> {
    build_vpk_v2_dir_with_external_preload(entries, inline_data, &[])
}

/// Builds a VPK v2 `_dir.vpk` binary with `ArchiveMD5SectionSize = 0`, optional inline payload
/// (`archive_index == 0x7FFF`, zero preload), and a uniform `external_preload` prefix attached to
/// every external chunk entry (`archive_index != 0x7FFF`).
///
/// Passing `external_preload = &[0x00]` writes `preload_bytes = 1` on every virtual hero chunk
/// slot so Source 2's `CPackedStore::MapFile` cleanly skips `CreateFileMappingA`/`MapViewOfFile`
/// and uses direct non-cached `ReadFile` on Windows WinFsp.
pub fn build_vpk_v2_dir_with_external_preload(
    entries: &[VpkDirSpec],
    inline_data: &[u8],
    external_preload: &[u8],
) -> Result<Vec<u8>> {
    let ext_preload_len = u16::try_from(external_preload.len()).map_err(|_| {
        Error::InvalidVpk(format!(
            "external preload length {} exceeds u16::MAX",
            external_preload.len()
        ))
    })?;
    // Group by ext -> dir -> list of (name, spec)
    let mut tree_map: DirTree<'_> = BTreeMap::new();
    let mut seen_paths: HashSet<String> = HashSet::with_capacity(entries.len());
    let mut seen_triples: HashSet<(String, String, String)> = HashSet::with_capacity(entries.len());

    for spec in entries {
        if spec.path.as_bytes().contains(&0) {
            return Err(Error::InvalidVpk("VPK entry path contains NUL byte".into()));
        }
        let norm = normalize_path(&spec.path);
        if norm.ends_with('/')
            || norm
                .split('/')
                .any(|seg| seg.trim().is_empty() || seg == "." || seg == "..")
        {
            return Err(Error::InvalidVpk(format!(
                "VPK entry path '{}' has invalid path segment",
                spec.path
            )));
        }
        if !seen_paths.insert(norm.clone()) {
            return Err(Error::InvalidVpk(format!(
                "duplicate normalized VPK entry path '{norm}'"
            )));
        }
        if spec.archive_index == VPK_INLINE_ARCHIVE {
            let end = (spec.entry_offset as usize)
                .checked_add(spec.entry_length as usize)
                .ok_or_else(|| Error::InvalidVpk("inline entry offset+length overflow".into()))?;
            if end > inline_data.len() {
                return Err(Error::InvalidVpk(format!(
                    "inline VPK entry '{norm}' range [{}..{end}] exceeds inline_data length {}",
                    spec.entry_offset,
                    inline_data.len()
                )));
            }
        }
        let (dir, name, ext) = split_vpk_path(&norm)?;
        if !seen_triples.insert((ext.clone(), dir.clone(), name.clone())) {
            return Err(Error::InvalidVpk(format!(
                "duplicate VPK directory tuple ({ext}, {dir}, {name}) for '{norm}'"
            )));
        }
        tree_map
            .entry(ext)
            .or_default()
            .entry(dir)
            .or_default()
            .push((name, spec));
    }

    let mut tree = Vec::new();
    for (ext, dirs) in &tree_map {
        tree.extend_from_slice(ext.as_bytes());
        tree.push(0);
        for (dir, files) in dirs {
            tree.extend_from_slice(dir.as_bytes());
            tree.push(0);
            for (name, spec) in files {
                let use_preload = spec.archive_index != VPK_INLINE_ARCHIVE && ext_preload_len > 0;
                let preload_len = if use_preload { ext_preload_len } else { 0 };
                tree.extend_from_slice(name.as_bytes());
                tree.push(0);
                tree.extend_from_slice(&spec.crc32.to_le_bytes());
                tree.extend_from_slice(&preload_len.to_le_bytes());
                tree.extend_from_slice(&spec.archive_index.to_le_bytes());
                tree.extend_from_slice(&spec.entry_offset.to_le_bytes());
                tree.extend_from_slice(&spec.entry_length.to_le_bytes());
                tree.extend_from_slice(&VPK_TERMINATOR.to_le_bytes());
                if use_preload {
                    tree.extend_from_slice(external_preload);
                }
            }
            tree.push(0);
        }
        tree.push(0);
    }
    tree.push(0);

    let tree_size = u32::try_from(tree.len())
        .map_err(|_| Error::InvalidVpk("VPK tree exceeds 4 GiB".into()))?;
    let data_size = u32::try_from(inline_data.len())
        .map_err(|_| Error::InvalidVpk("inline data exceeds 4 GiB".into()))?;

    let mut out = Vec::with_capacity(28 + tree.len() + inline_data.len());
    out.extend_from_slice(&VPK_SIGNATURE.to_le_bytes());
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&tree_size.to_le_bytes());
    out.extend_from_slice(&data_size.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // archive_md5_section_size = 0 (skips VerifyChunksInRange)
    out.extend_from_slice(&0u32.to_le_bytes()); // other_md5_section_size = 0
    out.extend_from_slice(&0u32.to_le_bytes()); // signature_section_size = 0
    out.extend_from_slice(&tree);
    out.extend_from_slice(inline_data);
    Ok(out)
}

pub fn crc32(data: &[u8]) -> u32 {
    crc32fast::hash(data)
}

pub fn normalize_path(path: &str) -> String {
    path.trim()
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_ascii_lowercase()
}

fn read_cstr(buf: &[u8], cursor: &mut usize) -> Result<String> {
    let start = *cursor;
    while *cursor < buf.len() && buf[*cursor] != 0 {
        *cursor += 1;
    }
    if *cursor >= buf.len() {
        return Err(Error::InvalidVpk("unterminated string in VPK tree".into()));
    }
    let s = String::from_utf8_lossy(&buf[start..*cursor]).into_owned();
    *cursor += 1;
    Ok(s)
}

fn format_vpk_path(dir: &str, name: &str, ext: &str) -> String {
    let mut s = String::new();
    if dir != " " && !dir.is_empty() {
        s.push_str(dir);
        s.push('/');
    }
    s.push_str(name);
    if ext != " " && !ext.is_empty() {
        s.push('.');
        s.push_str(ext);
    }
    normalize_path(&s)
}

fn split_vpk_path(norm: &str) -> Result<(String, String, String)> {
    if norm.is_empty() || norm.ends_with('/') || norm.as_bytes().contains(&0) {
        return Err(Error::InvalidVpk("invalid VPK entry path".into()));
    }
    let (dir, filename) = match norm.rsplit_once('/') {
        Some((d, f)) => (d.to_string(), f),
        None => (" ".to_string(), norm),
    };
    if filename.is_empty() {
        return Err(Error::InvalidVpk("empty VPK entry filename".into()));
    }
    let (name, ext) = match filename.rsplit_once('.') {
        Some((n, e)) if !n.is_empty() && !e.is_empty() => (n.to_string(), e.to_string()),
        _ => (filename.to_string(), " ".to_string()),
    };
    if name.is_empty() {
        return Err(Error::InvalidVpk("empty VPK entry stem".into()));
    }
    Ok((dir, name, ext))
}

fn parse_vpk_header_and_tree(
    data: &[u8],
) -> Result<(u32, usize, usize, BTreeMap<String, VpkEntry>)> {
    if data.len() < 12 {
        return Err(Error::InvalidVpk("file shorter than 12-byte header".into()));
    }
    let sig = u32::from_le_bytes(data[0..4].try_into().unwrap());
    if sig != VPK_SIGNATURE {
        return Err(Error::InvalidVpk(format!(
            "bad signature 0x{sig:08x}, expected 0x{VPK_SIGNATURE:08x}"
        )));
    }
    let version = u32::from_le_bytes(data[4..8].try_into().unwrap());
    let tree_size = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;

    let hdr_size = match version {
        1 => 12usize,
        2 => 28usize,
        v => return Err(Error::InvalidVpk(format!("unsupported VPK version {v}"))),
    };
    let tree_end_usize = hdr_size
        .checked_add(tree_size)
        .ok_or_else(|| Error::InvalidVpk("tree_size overflow".into()))?;
    if data.len() < tree_end_usize {
        return Err(Error::InvalidVpk("truncated directory tree".into()));
    }
    let data_limit = if version == 2 {
        let data_size = u32::from_le_bytes(data[12..16].try_into().unwrap()) as usize;
        let lim = tree_end_usize
            .checked_add(data_size)
            .ok_or_else(|| Error::InvalidVpk("VPK v2 data_size overflow".into()))?;
        if lim > data.len() {
            return Err(Error::InvalidVpk(format!(
                "VPK v2 data section end {lim} exceeds buffer length {}",
                data.len()
            )));
        }
        lim
    } else {
        data.len()
    };

    let tree = &data[hdr_size..tree_end_usize];
    let mut cursor = 0usize;
    let mut entries = BTreeMap::new();

    loop {
        let ext = read_cstr(tree, &mut cursor)?;
        if ext.is_empty() {
            break;
        }
        loop {
            let dir = read_cstr(tree, &mut cursor)?;
            if dir.is_empty() {
                break;
            }
            loop {
                let name = read_cstr(tree, &mut cursor)?;
                if name.is_empty() {
                    break;
                }
                if cursor + 18 > tree.len() {
                    return Err(Error::InvalidVpk("truncated directory entry".into()));
                }
                let crc32 = u32::from_le_bytes(tree[cursor..cursor + 4].try_into().unwrap());
                let preload_len =
                    u16::from_le_bytes(tree[cursor + 4..cursor + 6].try_into().unwrap()) as usize;
                let archive_index =
                    u16::from_le_bytes(tree[cursor + 6..cursor + 8].try_into().unwrap());
                let entry_offset =
                    u32::from_le_bytes(tree[cursor + 8..cursor + 12].try_into().unwrap());
                let entry_length =
                    u32::from_le_bytes(tree[cursor + 12..cursor + 16].try_into().unwrap());
                let term =
                    u16::from_le_bytes(tree[cursor + 16..cursor + 18].try_into().unwrap());
                cursor += 18;
                if term != VPK_TERMINATOR {
                    return Err(Error::InvalidVpk(format!(
                        "bad entry terminator 0x{term:04x}"
                    )));
                }
                if cursor + preload_len > tree.len() {
                    return Err(Error::InvalidVpk("truncated preload bytes".into()));
                }
                let preload = tree[cursor..cursor + preload_len].to_vec();
                cursor += preload_len;

                let full = format_vpk_path(&dir, &name, &ext);
                entries.insert(
                    full.clone(),
                    VpkEntry {
                        path: full,
                        crc32,
                        archive_index,
                        entry_offset,
                        entry_length,
                        preload,
                    },
                );
            }
        }
    }

    Ok((version, tree_end_usize, data_limit, entries))
}

fn validate_untrusted_raw_component(comp: &str, allow_slash: bool) -> bool {
    if comp.len() > 260
        || comp.contains('\\')
        || comp.contains('\0')
        || comp.contains(':')
        || comp.chars().any(char::is_control)
    {
        return false;
    }
    if comp != " " && comp.trim() != comp {
        return false;
    }
    if !allow_slash && comp.contains('/') {
        return false;
    }
    if allow_slash && comp != " " {
        if comp.starts_with('/') || comp.ends_with('/') {
            return false;
        }
        if comp
            .split('/')
            .any(|seg| seg.trim().is_empty() || seg.trim() != seg || seg.ends_with('.'))
        {
            return false;
        }
    }
    true
}

fn parse_untrusted_inline_bytes(
    bytes: &[u8],
    max_bytes: usize,
    dir_path: PathBuf,
) -> Result<VpkArchive> {
    if bytes.len() < 12 {
        return Err(Error::InvalidVpk("file shorter than 12-byte header".into()));
    }
    let sig = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
    if sig != VPK_SIGNATURE {
        return Err(Error::InvalidVpk(format!(
            "bad signature 0x{sig:08x}, expected 0x{VPK_SIGNATURE:08x}"
        )));
    }
    let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    let tree_size = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;

    let hdr_size = match version {
        1 => 12usize,
        2 => 28usize,
        v => return Err(Error::InvalidVpk(format!("unsupported VPK version {v}"))),
    };
    let tree_end_usize = hdr_size
        .checked_add(tree_size)
        .ok_or_else(|| Error::InvalidVpk("tree_size overflow".into()))?;
    if bytes.len() < tree_end_usize {
        return Err(Error::InvalidVpk("truncated directory tree".into()));
    }
    let data_limit = if version == 2 {
        let data_size = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let lim = tree_end_usize
            .checked_add(data_size)
            .ok_or_else(|| Error::InvalidVpk("VPK v2 data_size overflow".into()))?;
        if lim > bytes.len() {
            return Err(Error::InvalidVpk(format!(
                "untrusted VPK v2 data section end {lim} exceeds buffer length {}",
                bytes.len()
            )));
        }
        lim
    } else {
        bytes.len()
    };

    let tree = &bytes[hdr_size..tree_end_usize];
    let mut cursor = 0usize;
    let mut raw_entry_count = 0usize;
    let mut tree_tokens = 0usize;
    const MAX_UNTRUSTED_TREE_TOKENS: usize = MAX_UNTRUSTED_VPK_ENTRIES * 8;
    let mut cumulative_logical = 0usize;
    let mut entries: BTreeMap<String, VpkEntry> = BTreeMap::new();
    let mut inline_ranges: Vec<(usize, usize)> = Vec::new();

    loop {
        tree_tokens += 1;
        if tree_tokens > MAX_UNTRUSTED_TREE_TOKENS {
            return Err(Error::InvalidVpk(format!(
                "untrusted VPK tree token count exceeds {MAX_UNTRUSTED_TREE_TOKENS} cap"
            )));
        }
        let ext = read_cstr(tree, &mut cursor)?;
        if ext.is_empty() {
            break;
        }
        if !validate_untrusted_raw_component(&ext, false) {
            return Err(Error::InvalidVpk(format!(
                "untrusted VPK contains unsafe extension '{ext}'"
            )));
        }
        loop {
            tree_tokens += 1;
            if tree_tokens > MAX_UNTRUSTED_TREE_TOKENS {
                return Err(Error::InvalidVpk(format!(
                    "untrusted VPK tree token count exceeds {MAX_UNTRUSTED_TREE_TOKENS} cap"
                )));
            }
            let dir = read_cstr(tree, &mut cursor)?;
            if dir.is_empty() {
                break;
            }
            if !validate_untrusted_raw_component(&dir, true) {
                return Err(Error::InvalidVpk(format!(
                    "untrusted VPK contains unsafe directory '{dir}'"
                )));
            }
            loop {
                tree_tokens += 1;
                if tree_tokens > MAX_UNTRUSTED_TREE_TOKENS {
                    return Err(Error::InvalidVpk(format!(
                        "untrusted VPK tree token count exceeds {MAX_UNTRUSTED_TREE_TOKENS} cap"
                    )));
                }
                let name = read_cstr(tree, &mut cursor)?;
                if name.is_empty() {
                    break;
                }
                if !validate_untrusted_raw_component(&name, false) {
                    return Err(Error::InvalidVpk(format!(
                        "untrusted VPK contains unsafe filename '{name}'"
                    )));
                }
                raw_entry_count += 1;
                if raw_entry_count > MAX_UNTRUSTED_VPK_ENTRIES {
                    return Err(Error::InvalidVpk(format!(
                        "untrusted VPK raw entry count exceeds {MAX_UNTRUSTED_VPK_ENTRIES} cap"
                    )));
                }

                if cursor + 18 > tree.len() {
                    return Err(Error::InvalidVpk("truncated directory entry".into()));
                }
                let crc32 = u32::from_le_bytes(tree[cursor..cursor + 4].try_into().unwrap());
                let preload_len =
                    u16::from_le_bytes(tree[cursor + 4..cursor + 6].try_into().unwrap()) as usize;
                let archive_index =
                    u16::from_le_bytes(tree[cursor + 6..cursor + 8].try_into().unwrap());
                let entry_offset =
                    u32::from_le_bytes(tree[cursor + 8..cursor + 12].try_into().unwrap());
                let entry_length =
                    u32::from_le_bytes(tree[cursor + 12..cursor + 16].try_into().unwrap());
                let term =
                    u16::from_le_bytes(tree[cursor + 16..cursor + 18].try_into().unwrap());
                cursor += 18;
                if term != VPK_TERMINATOR {
                    return Err(Error::InvalidVpk(format!(
                        "bad entry terminator 0x{term:04x}"
                    )));
                }
                if cursor + preload_len > tree.len() {
                    return Err(Error::InvalidVpk("truncated preload bytes".into()));
                }
                let preload = tree[cursor..cursor + preload_len].to_vec();
                cursor += preload_len;

                let full = format_vpk_path(&dir, &name, &ext);
                if full.is_empty()
                    || full.len() > 260
                    || full.starts_with('/')
                    || full.ends_with('/')
                    || full.contains('\\')
                    || full.contains('\0')
                    || full.contains(':')
                    || full
                        .split('/')
                        .any(|seg| seg.is_empty() || seg.ends_with('.') || seg.ends_with(' '))
                {
                    return Err(Error::InvalidVpk(format!(
                        "untrusted VPK contains unsafe path '{full}'"
                    )));
                }
                if entries.contains_key(&full) {
                    return Err(Error::InvalidVpk(format!(
                        "untrusted VPK contains duplicate path '{full}'"
                    )));
                }
                if archive_index != VPK_INLINE_ARCHIVE {
                    return Err(Error::InvalidVpk(format!(
                        "untrusted VPK entry '{full}' references external archive {archive_index}"
                    )));
                }

                let total_entry = preload
                    .len()
                    .checked_add(entry_length as usize)
                    .ok_or_else(|| Error::InvalidVpk("entry length overflow".into()))?;
                if total_entry > max_bytes {
                    return Err(Error::InvalidVpk(format!(
                        "untrusted VPK entry '{full}' size {total_entry} exceeds {max_bytes} cap"
                    )));
                }
                cumulative_logical = cumulative_logical
                    .checked_add(total_entry)
                    .ok_or_else(|| Error::InvalidVpk("cumulative entry size overflow".into()))?;
                if cumulative_logical > max_bytes {
                    return Err(Error::InvalidVpk(format!(
                        "untrusted VPK cumulative logical bytes {cumulative_logical} exceeds {max_bytes} cap"
                    )));
                }

                if entry_length > 0 {
                    let start = tree_end_usize
                        .checked_add(entry_offset as usize)
                        .ok_or_else(|| Error::InvalidVpk("inline offset overflow".into()))?;
                    let end = start
                        .checked_add(entry_length as usize)
                        .ok_or_else(|| Error::InvalidVpk("inline end overflow".into()))?;
                    if end > data_limit {
                        return Err(Error::InvalidVpk(format!(
                            "untrusted VPK entry '{full}' range [{start}..{end}] exceeds data section limit {data_limit}"
                        )));
                    }
                    inline_ranges.push((start, end));
                }

                entries.insert(
                    full.clone(),
                    VpkEntry {
                        path: full,
                        crc32,
                        archive_index,
                        entry_offset,
                        entry_length,
                        preload,
                    },
                );
            }
        }
    }

    inline_ranges.sort_unstable();
    for pair in inline_ranges.windows(2) {
        if pair[0].1 > pair[1].0 {
            return Err(Error::InvalidVpk(format!(
                "untrusted VPK has overlapping inline entry ranges [{}..{}] and [{}..{}]",
                pair[0].0, pair[0].1, pair[1].0, pair[1].1
            )));
        }
    }

    // Materialize validated inline payloads directly into `entry.preload` so callers get
    // zero-TOCTOU, zero-temp-file reads with `read_entry()`.
    for entry in entries.values_mut() {
        if entry.entry_length > 0 {
            let start = tree_end_usize + entry.entry_offset as usize;
            let end = start + entry.entry_length as usize;
            entry.preload.reserve(entry.entry_length as usize);
            entry.preload.extend_from_slice(&bytes[start..end]);
            entry.entry_offset = 0;
            entry.entry_length = 0;
        }
    }

    Ok(VpkArchive {
        dir_path,
        version,
        tree_end: tree_end_usize as u64,
        data_limit: Some(data_limit as u64),
        entries,
    })
}

/// Resolves the external chunk file path (`<prefix>_NNN.vpk` or `<prefix>_NNN.VPK`)
/// corresponding to a `_dir.vpk` archive path (case-insensitive `_dir.vpk` suffix).
pub fn resolve_chunk_file_path(dir_path: &Path, archive_index: u16) -> Result<PathBuf> {
    chunk_file_path(dir_path, archive_index)
}

fn chunk_file_path(dir_path: &Path, archive_index: u16) -> Result<PathBuf> {
    let fname = dir_path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| Error::InvalidVpk("non-UTF8 VPK path".into()))?;
    let suffix_len = "_dir.vpk".len();
    if fname.len() <= suffix_len || !fname.to_ascii_lowercase().ends_with("_dir.vpk") {
        return Err(Error::InvalidVpk(format!(
            "cannot resolve chunk {archive_index:03} for non-_dir VPK '{fname}'"
        )));
    }
    let prefix = &fname[..fname.len() - suffix_len];
    let lower_ext = dir_path.with_file_name(format!("{prefix}_{archive_index:03}.vpk"));
    if lower_ext.is_file() {
        return Ok(lower_ext);
    }
    let upper_ext = dir_path.with_file_name(format!("{prefix}_{archive_index:03}.VPK"));
    if upper_ext.is_file() {
        return Ok(upper_ext);
    }
    Ok(lower_ext)
}

#[test]
fn borrowed_untrusted_inline() {
    let spec = VpkDirSpec {
        path: "test/file.bin".into(),
        crc32: crc32(b"abc"),
        archive_index: VPK_INLINE_ARCHIVE,
        entry_offset: 0,
        entry_length: 3,
    };
    let bytes = build_vpk_v2_dir(&[spec], b"abc").unwrap();
    let parse = VpkArchive::open_untrusted_inline_from_slice;
    let archive = parse(&bytes, bytes.len()).unwrap();
    assert_eq!(archive.read_entry("test/file.bin").unwrap(), b"abc");
    assert!(parse(&bytes, bytes.len() - 1).is_err());
    assert!(parse(&bytes[..bytes.len() - 1], bytes.len()).is_err());
}

#[test]
fn untrusted_inline_rejects_ambiguous_paths_and_bad_ranges() {
    let spec = |path: &str, offset| VpkDirSpec {
        path: path.into(),
        crc32: 0,
        archive_index: VPK_INLINE_ARCHIVE,
        entry_offset: offset,
        entry_length: 1,
    };
    let valid = build_vpk_v2_dir(&[spec("test/file.bin", 0)], b"a").unwrap();
    let reject = |bytes: &[u8]| {
        assert!(VpkArchive::open_untrusted_inline_from_slice(bytes, bytes.len()).is_err());
        assert!(VpkArchive::open_untrusted_inline_from_bytes(bytes.to_vec(), bytes.len()).is_err());
    };
    for n in 0..valid.len() {
        reject(&valid[..n]);
    }
    let replace = |bytes: &[u8], from: &[u8], to: &[u8]| {
        let mut data = bytes.to_vec();
        let i = data.windows(from.len()).position(|s| s == from).unwrap();
        data[i..i + from.len()].copy_from_slice(to);
        data
    };
    for dir in [b"../a", b"/abc", b"a\\bc", b"abc.", b"abc ", b"a./b", b"a /b"] {
        reject(&replace(&valid, b"test", dir));
    }
    reject(&replace(&valid, b"bin", b"bi."));
    let pair = build_vpk_v2_dir(&[spec("test/file.bin", 0), spec("test/name.bin", 1)], b"ab").unwrap();
    reject(&replace(&pair, b"name", b"FiLe"));
    let record = 28 + b"bin\0test\0file\0".len();
    for (pos, value) in [(8, u32::MAX), (12, u32::MAX), (record + 8, u32::MAX),
                         (record + 12, u32::MAX)] {
        let mut data = valid.clone();
        data[pos..pos + 4].copy_from_slice(&value.to_le_bytes());
        reject(&data);
    }
    let entries: Vec<_> = (0..=MAX_UNTRUSTED_VPK_ENTRIES)
        .map(|i| spec(&format!("test/{i}.bin"), i as u32)).collect();
    reject(&build_vpk_v2_dir(&entries, &vec![0; entries.len()]).unwrap());
}
