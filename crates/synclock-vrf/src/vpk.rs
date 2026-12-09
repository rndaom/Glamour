//! Valve Packfile (VPK v1/v2) reader and virtual-directory writer.
//!
//! Virtual VPK directories emit VPK v2 with `ArchiveMD5SectionSize = 0` and
//! `PreloadBytes = 0`, which Deadlock's `CPackedStore` accepts without CRC32 or
//! chunk MD5 verification.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::{Error, Result};

pub const VPK_SIGNATURE: u32 = 0x55AA_1234;
pub const VPK_INLINE_ARCHIVE: u16 = 0x7FFF;
pub const VPK_TERMINATOR: u16 = 0xFFFF;
pub const MAX_UNTRUSTED_VPK_BYTES: usize = 40 * 1024 * 1024;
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
            entries,
        })
    }

    /// Opens an untrusted peer VPK slice strictly enforcing inline-only entries (`0x7FFF`),
    /// file size cap, entry count cap, valid in-bounds offsets, and path-traversal rejection.
    pub fn open_untrusted_inline(dir_path: impl AsRef<Path>, max_bytes: usize) -> Result<Self> {
        let dir_path = dir_path.as_ref();
        let meta = std::fs::metadata(dir_path)?;
        let file_len = meta.len();
        if file_len as usize > max_bytes {
            return Err(Error::InvalidVpk(format!(
                "untrusted VPK size {file_len} exceeds {max_bytes} byte cap"
            )));
        }
        let vpk = Self::open(dir_path)?;
        if vpk.entries.len() > MAX_UNTRUSTED_VPK_ENTRIES {
            return Err(Error::InvalidVpk(format!(
                "untrusted VPK entry count {} exceeds {MAX_UNTRUSTED_VPK_ENTRIES} cap",
                vpk.entries.len()
            )));
        }
        for (path, entry) in &vpk.entries {
            if entry.archive_index != VPK_INLINE_ARCHIVE {
                return Err(Error::InvalidVpk(format!(
                    "untrusted VPK entry '{path}' references external archive {}",
                    entry.archive_index
                )));
            }
            if path.is_empty()
                || path.len() > 260
                || path.starts_with('/')
                || path.contains('\\')
                || path.contains('\0')
                || path.split('/').any(|seg| seg == ".." || seg == ".")
            {
                return Err(Error::InvalidVpk(format!(
                    "untrusted VPK contains unsafe path '{path}'"
                )));
            }
            let total_entry = entry
                .preload
                .len()
                .checked_add(entry.entry_length as usize)
                .ok_or_else(|| Error::InvalidVpk("entry length overflow".into()))?;
            if total_entry > max_bytes {
                return Err(Error::InvalidVpk(format!(
                    "untrusted VPK entry '{path}' size {total_entry} exceeds {max_bytes} cap"
                )));
            }
            let end_off = vpk
                .tree_end
                .checked_add(entry.entry_offset as u64)
                .and_then(|o| o.checked_add(entry.entry_length as u64))
                .ok_or_else(|| Error::InvalidVpk("inline offset overflow".into()))?;
            if end_off > file_len {
                return Err(Error::InvalidVpk(format!(
                    "untrusted VPK entry '{path}' range ends at {end_off} past EOF {file_len}"
                )));
            }
        }
        Ok(vpk)
    }

    pub fn contains(&self, path: &str) -> bool {
        self.entries.contains_key(&normalize_path(path))
    }

    pub fn get(&self, path: &str) -> Option<&VpkEntry> {
        self.entries.get(&normalize_path(path))
    }

    /// Reads the complete bytes (preload + archive payload) of a VPK entry.
    pub fn read_entry(&self, path: &str) -> Result<Vec<u8>> {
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
        let mut out = Vec::with_capacity(total_len);
        out.extend_from_slice(&entry.preload);

        if entry.entry_length == 0 {
            return Ok(out);
        }

        if entry.archive_index == VPK_INLINE_ARCHIVE {
            let mut f = File::open(&self.dir_path)?;
            f.seek(SeekFrom::Start(self.tree_end + entry.entry_offset as u64))?;
            let start = out.len();
            out.resize(start + entry.entry_length as usize, 0);
            f.read_exact(&mut out[start..])?;
        } else {
            let chunk_path = chunk_file_path(&self.dir_path, entry.archive_index)?;
            let mut f = File::open(&chunk_path)?;
            f.seek(SeekFrom::Start(entry.entry_offset as u64))?;
            let start = out.len();
            out.resize(start + entry.entry_length as usize, 0);
            f.read_exact(&mut out[start..])?;
        }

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
    // Group by ext -> dir -> list of (name, spec)
    let mut tree_map: DirTree<'_> = BTreeMap::new();

    for spec in entries {
        let norm = normalize_path(&spec.path);
        let (dir, name, ext) = split_vpk_path(&norm)?;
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
                tree.extend_from_slice(name.as_bytes());
                tree.push(0);
                tree.extend_from_slice(&spec.crc32.to_le_bytes());
                tree.extend_from_slice(&0u16.to_le_bytes()); // preload_bytes = 0
                tree.extend_from_slice(&spec.archive_index.to_le_bytes());
                tree.extend_from_slice(&spec.entry_offset.to_le_bytes());
                tree.extend_from_slice(&spec.entry_length.to_le_bytes());
                tree.extend_from_slice(&VPK_TERMINATOR.to_le_bytes());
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
    if norm.is_empty() {
        return Err(Error::InvalidVpk("empty VPK entry path".into()));
    }
    let (dir, filename) = match norm.rsplit_once('/') {
        Some((d, f)) => (d.to_string(), f),
        None => (" ".to_string(), norm),
    };
    let (name, ext) = match filename.rsplit_once('.') {
        Some((n, e)) if !n.is_empty() && !e.is_empty() => (n.to_string(), e.to_string()),
        _ => (filename.to_string(), " ".to_string()),
    };
    Ok((dir, name, ext))
}

fn chunk_file_path(dir_path: &Path, archive_index: u16) -> Result<PathBuf> {
    let fname = dir_path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| Error::InvalidVpk("non-UTF8 VPK path".into()))?;
    let prefix = fname.strip_suffix("_dir.vpk").ok_or_else(|| {
        Error::InvalidVpk(format!(
            "cannot resolve chunk {archive_index:03} for non-_dir VPK '{fname}'"
        ))
    })?;
    Ok(dir_path.with_file_name(format!("{prefix}_{archive_index:03}.vpk")))
}
