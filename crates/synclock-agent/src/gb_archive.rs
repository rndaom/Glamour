//! Safe payload detection, bounded ZIP archive extraction, and deterministic single-hero VPK
//! slicing for untrusted GameBanana and peer mod downloads.

use std::io::{Cursor, Read};

use synclock_safety::classifier::classify_vpk;
use synclock_vrf::hero_catalog::HeroCatalog;
use synclock_vrf::slice_codec::SYNC_MAGIC;
use synclock_vrf::vpk::{
    MAX_UNTRUSTED_VPK_BYTES, VPK_INLINE_ARCHIVE, VPK_SIGNATURE, VpkArchive, VpkDirSpec,
    build_vpk_v2_dir, crc32,
};
use thiserror::Error;
use zip::ZipArchive;

use crate::identity::sha256_hex;

/// Source / Source 2 VPK little-endian magic (`0x55AA1234` -> `[0x34, 0x12, 0xAA, 0x55]`).
pub const VPK_MAGIC: [u8; 4] = VPK_SIGNATURE.to_le_bytes();
/// Synclock `SYNC` v1 zstd wire bundle magic (`"SYNC"`).
pub const SYNC_BUNDLE_MAGIC: [u8; 4] = SYNC_MAGIC;
/// ZIP local file header magic (`PK\x03\x04`).
pub const ZIP_LOCAL_FILE_MAGIC: [u8; 4] = [0x50, 0x4B, 0x03, 0x04];
/// Empty ZIP end-of-central-directory magic (`PK\x05\x06`).
pub const ZIP_EMPTY_MAGIC: [u8; 4] = [0x50, 0x4B, 0x05, 0x06];
/// Spanned ZIP archive magic (`PK\x07\x08`).
pub const ZIP_SPANNED_MAGIC: [u8; 4] = [0x50, 0x4B, 0x07, 0x08];
/// 7-Zip archive magic (`37 7A BC AF 27 1C`).
pub const SEVEN_ZIP_MAGIC: [u8; 6] = [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C];
/// RAR (v4/v5) archive magic prefix (`52 61 72 21`, ASCII `"Rar!"`).
pub const RAR_MAGIC: [u8; 4] = [0x52, 0x61, 0x72, 0x21];

/// Maximum compressed download size accepted from GameBanana CDN (192 MiB).
pub const MAX_GB_ARCHIVE_BYTES: usize = 192 * 1024 * 1024;
/// Maximum direct pre-sliced VPK download size (matches `MAX_UNTRUSTED_VPK_BYTES` = 160 MiB).
pub const MAX_DIRECT_SLICE_BYTES: usize = MAX_UNTRUSTED_VPK_BYTES;
/// Maximum total uncompressed bytes read across a ZIP archive (192 MiB).
pub const MAX_ZIP_UNCOMPRESSED_BYTES: usize = 192 * 1024 * 1024;
/// Maximum number of entries allowed in an untrusted ZIP archive.
pub const MAX_ZIP_ENTRIES: usize = 128;
/// Minimum decompressed entry size (1 MiB) before applying the zip-bomb compression ratio guard.
pub const ZIP_RATIO_CHECK_MIN_BYTES: usize = 1024 * 1024;
/// Maximum allowed uncompressed/compressed ratio once an entry exceeds `ZIP_RATIO_CHECK_MIN_BYTES`.
pub const MAX_ZIP_COMPRESSION_RATIO: u64 = 100;

const MAX_ARCHIVE_PATH_LEN: usize = 512;
const STREAM_CHUNK_BYTES: usize = 64 * 1024;
const INITIAL_EXTRACT_CAPACITY_CAP: usize = 256 * 1024;

/// Suspicious executable, script, and native-library extensions rejected anywhere inside a ZIP.
const DISALLOWED_ARCHIVE_EXTENSIONS: &[&str] = &[
    "exe", "dll", "bat", "cmd", "ps1", "sh", "vbs", "vbe", "scr", "msi", "msp", "so", "dylib",
    "com", "pif", "hta", "cpl", "sys", "appimage",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadFormat {
    Vpk,
    SyncBundle,
    Zip,
    SevenZip,
    Rar,
    Unknown,
}

/// Detects download payload format strictly from magic bytes rather than URL/filename extension.
pub fn detect_payload_format(bytes: &[u8]) -> PayloadFormat {
    if bytes.starts_with(&VPK_MAGIC) {
        PayloadFormat::Vpk
    } else if bytes.starts_with(&SYNC_BUNDLE_MAGIC) {
        PayloadFormat::SyncBundle
    } else if bytes.starts_with(&ZIP_LOCAL_FILE_MAGIC)
        || bytes.starts_with(&ZIP_EMPTY_MAGIC)
        || bytes.starts_with(&ZIP_SPANNED_MAGIC)
    {
        PayloadFormat::Zip
    } else if bytes.starts_with(&SEVEN_ZIP_MAGIC) {
        PayloadFormat::SevenZip
    } else if bytes.starts_with(&RAR_MAGIC) {
        PayloadFormat::Rar
    } else {
        PayloadFormat::Unknown
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ArchiveLimits {
    pub max_compressed_bytes: usize,
    pub max_uncompressed_bytes: usize,
    pub max_entries: usize,
    pub ratio_check_min_bytes: usize,
    pub max_compression_ratio: u64,
    pub max_final_slice_bytes: usize,
}

impl Default for ArchiveLimits {
    fn default() -> Self {
        Self {
            max_compressed_bytes: MAX_GB_ARCHIVE_BYTES,
            max_uncompressed_bytes: MAX_ZIP_UNCOMPRESSED_BYTES,
            max_entries: MAX_ZIP_ENTRIES,
            ratio_check_min_bytes: ZIP_RATIO_CHECK_MIN_BYTES,
            max_compression_ratio: MAX_ZIP_COMPRESSION_RATIO,
            max_final_slice_bytes: MAX_DIRECT_SLICE_BYTES,
        }
    }
}

#[derive(Debug, Error)]
pub enum ArchiveError {
    #[error("download payload exceeds {limit} byte cap ({actual} bytes)")]
    OversizedPayload { actual: usize, limit: usize },

    #[error("unsupported archive format '{format}' (cannot unpack directly)")]
    UnsupportedArchiveFormat { format: &'static str },

    #[error("unrecognized payload format (expected VPK v2 or ZIP)")]
    UnknownPayloadFormat,

    #[error("invalid or corrupt ZIP archive: {0}")]
    CorruptZip(String),

    #[error("ZIP archive exceeds maximum entry count ({actual} > {limit})")]
    TooManyEntries { actual: usize, limit: usize },

    #[error("ZIP archive contains unsafe path '{path}': {reason}")]
    UnsafePath { path: String, reason: &'static str },

    #[error("ZIP archive contains disallowed executable payload '{path}'")]
    DisallowedExecutable { path: String },

    #[error("ZIP archive contains symlink entry '{path}'")]
    DisallowedSymlink { path: String },

    #[error("ZIP archive contains encrypted entry '{path}'")]
    EncryptedEntry { path: String },

    #[error("ZIP archive exceeds uncompressed size cap of {limit} bytes")]
    UncompressedSizeExceeded { limit: usize },

    #[error("ZIP archive triggered zip-bomb compression ratio guard on '{path}'")]
    ZipBomb { path: String },

    #[error("ZIP archive contains no .vpk files")]
    NoVpkInArchive,

    #[error("archive only contains split multi-chunk VPK files without self-contained inline data")]
    SplitMultiChunkVpk,

    #[error("invalid or unsafe VPK payload: {0}")]
    InvalidVpk(String),

    #[error("no VPK in archive contains assets for hero '{hero_slug}'")]
    HeroNotFound { hero_slug: String },

    #[error("sliced hero VPK exceeds {limit} byte cap ({actual} bytes)")]
    SlicedVpkOversized { actual: usize, limit: usize },

    #[error("I/O error while inspecting archive: {0}")]
    Io(#[from] std::io::Error),
}

impl ArchiveError {
    /// Returns true for security policy violations (malicious ZIP paths, executable payloads,
    /// symlinks, encrypted archives, zip bombs) that must block immediately rather than silently
    /// falling back to another source.
    ///
    /// Benign structural caps (e.g. `TooManyEntries` on large mod packs, oversized multi-hero
    /// archives, `.7z`/`.rar`, split multi-chunk VPKs) return `false` so R2 fallback may recover
    /// when permitted by user policy (AGT-M4).
    pub fn is_hard_security_rejection(&self) -> bool {
        matches!(
            self,
            Self::UnsafePath { .. }
                | Self::DisallowedExecutable { .. }
                | Self::DisallowedSymlink { .. }
                | Self::EncryptedEntry { .. }
                | Self::UncompressedSizeExceeded { .. }
                | Self::ZipBomb { .. }
        )
    }

    /// Returns true if an R2 pre-sliced fallback (`/v1/slices/<sha256>`) may recover from this error
    /// (for example, `.7z`/`.rar` archives, split multi-chunk VPKs, or oversized multi-hero packs).
    pub fn is_r2_fallback_eligible(&self) -> bool {
        !self.is_hard_security_rejection()
    }
}

#[derive(Debug, Clone)]
pub struct ExtractedZipVpk {
    pub archive_path: String,
    pub bytes: Vec<u8>,
    pub sha256: String,
}

#[derive(Debug, Clone)]
pub struct SlicedVpkResult {
    /// Deterministic single-hero inline VPK v2 bytes (byte-identical to `LocalModLibrary::export_hero_slice_vpk`).
    pub sliced_vpk_bytes: Vec<u8>,
    pub sliced_sha256: String,
    /// True when the input VPK already contained strictly `target_hero_slug` (zero other heroes,
    /// zero global-only entries, zero unclassified entries) and fit within `max_final_slice_bytes`.
    pub already_clean_single_hero: bool,
    pub hero_file_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashMatchKind {
    /// Expected SHA-256 matched the final single-hero VPK bytes ready for `apply_downloaded_peer_mod`.
    FinalVpkBytes,
    /// Expected SHA-256 matched the raw VPK before hero-slicing (direct multi-hero VPK or inner ZIP VPK).
    RawVpkBytes,
    /// Expected SHA-256 matched the outer ZIP archive bytes.
    OuterArchiveBytes,
    /// Caller passed `expected_sha256 = None`.
    Unchecked,
}

#[derive(Debug, Clone)]
pub struct ResolvedPeerPayload {
    pub source_format: PayloadFormat,
    /// Clean, single-hero inline VPK v2 bytes ready for `SynclockEngine::apply_downloaded_peer_mod`.
    pub vpk_bytes: Vec<u8>,
    /// Lowercase hex SHA-256 of `vpk_bytes`.
    pub vpk_sha256: String,
    /// How `expected_sha256` matched (or `None` when `expected_sha256` was supplied and did not match).
    pub hash_match: Option<HashMatchKind>,
    /// Normalized path of the selected `.vpk` inside the ZIP, when extracted from a ZIP archive.
    pub selected_archive_entry: Option<String>,
}

/// Validates a single ZIP entry path against traversal, absolute/root-escaping paths,
/// Windows drive prefixes, NUL/control bytes, and suspicious executable extensions.
pub fn validate_zip_entry_path(raw_name: &str) -> Result<String, ArchiveError> {
    if raw_name.is_empty() {
        return Err(ArchiveError::UnsafePath {
            path: String::new(),
            reason: "empty entry path",
        });
    }
    if raw_name.len() > MAX_ARCHIVE_PATH_LEN {
        return Err(ArchiveError::UnsafePath {
            path: raw_name.chars().take(64).collect(),
            reason: "path exceeds maximum length",
        });
    }
    if raw_name.bytes().any(|b| b == 0 || b < 0x20 || b == 0x7F) {
        return Err(ArchiveError::UnsafePath {
            path: raw_name.escape_debug().to_string(),
            reason: "contains NUL or control character",
        });
    }
    if raw_name.starts_with('/') || raw_name.starts_with('\\') {
        return Err(ArchiveError::UnsafePath {
            path: raw_name.to_string(),
            reason: "absolute or root-escaping path",
        });
    }
    if raw_name.contains(':') {
        return Err(ArchiveError::UnsafePath {
            path: raw_name.to_string(),
            reason: "contains drive prefix or colon",
        });
    }

    let is_dir = raw_name.ends_with('/') || raw_name.ends_with('\\');
    let mut normalized_segments = Vec::new();
    for seg in raw_name.split(['/', '\\']) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(ArchiveError::UnsafePath {
                path: raw_name.to_string(),
                reason: "parent directory traversal ('..')",
            });
        }
        normalized_segments.push(seg);
    }

    let normalized = normalized_segments.join("/");
    if !is_dir
        && let Some(file_name) = normalized_segments.last()
        && is_disallowed_executable_name(file_name)
    {
        return Err(ArchiveError::DisallowedExecutable { path: normalized });
    }

    Ok(normalized)
}

fn is_disallowed_executable_name(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    let trimmed = lower.trim_end_matches(|c: char| c == '.' || c.is_ascii_whitespace());
    if let Some((_, ext)) = trimmed.rsplit_once('.')
        && DISALLOWED_ARCHIVE_EXTENSIONS.contains(&ext)
    {
        return true;
    }
    if let Some(idx) = trimmed.rfind(".so.") {
        let ver = &trimmed[idx + 4..];
        if !ver.is_empty() && ver.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            return true;
        }
    }
    false
}

fn is_ignored_metadata_entry(normalized_path: &str) -> bool {
    if normalized_path.starts_with("__MACOSX/")
        || normalized_path.eq_ignore_ascii_case("__MACOSX")
    {
        return true;
    }
    normalized_path
        .rsplit('/')
        .next()
        .is_some_and(|name| name.starts_with("._"))
}

fn looks_like_split_vpk_chunk_name(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let Some(stem) = lower.strip_suffix(".vpk") else {
        return false;
    };
    let bytes = stem.as_bytes();
    bytes.len() >= 4
        && bytes[bytes.len() - 4] == b'_'
        && bytes[bytes.len() - 3..].iter().all(u8::is_ascii_digit)
}

/// Scans an untrusted ZIP archive for security violations across ALL entries, then extracts
/// `.vpk` entries using strict streaming uncompressed-size and compression-ratio guards.
///
/// Never trusts the ZIP header's declared uncompressed size for buffer allocation or read limits.
pub fn inspect_zip_vpk_entries(
    zip_bytes: &[u8],
    limits: &ArchiveLimits,
) -> Result<Vec<ExtractedZipVpk>, ArchiveError> {
    if zip_bytes.len() > limits.max_compressed_bytes {
        return Err(ArchiveError::OversizedPayload {
            actual: zip_bytes.len(),
            limit: limits.max_compressed_bytes,
        });
    }
    if zip_bytes.starts_with(&ZIP_SPANNED_MAGIC) {
        return Err(ArchiveError::UnsupportedArchiveFormat {
            format: "spanned-zip",
        });
    }
    if zip_bytes.starts_with(&ZIP_EMPTY_MAGIC) {
        return Err(ArchiveError::NoVpkInArchive);
    }
    if !zip_bytes.starts_with(&ZIP_LOCAL_FILE_MAGIC) {
        return Err(ArchiveError::CorruptZip(
            "missing ZIP local file header magic".into(),
        ));
    }

    let mut archive = ZipArchive::new(Cursor::new(zip_bytes))
        .map_err(|e| ArchiveError::CorruptZip(e.to_string()))?;

    if archive.len() > limits.max_entries {
        return Err(ArchiveError::TooManyEntries {
            actual: archive.len(),
            limit: limits.max_entries,
        });
    }

    // Pass 1: Audit every central-directory entry BEFORE decompressing a single byte.
    let mut vpk_entries: Vec<(usize, String)> = Vec::new();
    let mut declared_total: u64 = 0;

    for idx in 0..archive.len() {
        let raw_entry = archive
            .by_index_raw(idx)
            .map_err(|e| ArchiveError::CorruptZip(e.to_string()))?;
        let raw_name = std::str::from_utf8(raw_entry.name_raw()).map_err(|_| {
            ArchiveError::UnsafePath {
                path: String::from_utf8_lossy(raw_entry.name_raw()).into_owned(),
                reason: "non-UTF8 entry path",
            }
        })?;
        let clean_path = validate_zip_entry_path(raw_name)?;

        if raw_entry.encrypted() {
            return Err(ArchiveError::EncryptedEntry { path: clean_path });
        }
        if raw_entry.is_symlink()
            || raw_entry
                .unix_mode()
                .is_some_and(|mode| (mode & 0o170000) == 0o120000)
        {
            return Err(ArchiveError::DisallowedSymlink { path: clean_path });
        }

        let is_dir = raw_name.ends_with('/') || raw_name.ends_with('\\');
        if !is_dir && !clean_path.is_empty() && raw_entry.enclosed_name().is_none() {
            return Err(ArchiveError::UnsafePath {
                path: clean_path,
                reason: "failed enclosed path validation",
            });
        }

        if !is_dir
            && !is_ignored_metadata_entry(&clean_path)
            && clean_path.to_ascii_lowercase().ends_with(".vpk")
        {
            declared_total = declared_total.saturating_add(raw_entry.size());
            if declared_total > limits.max_uncompressed_bytes as u64 {
                return Err(ArchiveError::UncompressedSizeExceeded {
                    limit: limits.max_uncompressed_bytes,
                });
            }
            vpk_entries.push((idx, clean_path));
        }
    }

    if vpk_entries.is_empty() {
        return Err(ArchiveError::NoVpkInArchive);
    }

    // Pass 2: Bounded streaming decompression of candidate `.vpk` files.
    let mut total_read: usize = 0;
    let mut out = Vec::with_capacity(vpk_entries.len());

    for (idx, clean_path) in vpk_entries {
        let mut entry = archive
            .by_index(idx)
            .map_err(|e| ArchiveError::CorruptZip(e.to_string()))?;
        let compressed_size = entry.compressed_size();
        let remaining = limits.max_uncompressed_bytes.saturating_sub(total_read);

        // Cap initial capacity so forged ZIP headers can never trigger huge upfront allocation.
        let init_cap = usize::try_from(entry.size())
            .unwrap_or(INITIAL_EXTRACT_CAPACITY_CAP)
            .min(INITIAL_EXTRACT_CAPACITY_CAP)
            .min(remaining);
        let mut buf = Vec::with_capacity(init_cap);

        let mut limited = (&mut entry).take((remaining as u64).saturating_add(1));
        let mut chunk = [0u8; STREAM_CHUNK_BYTES];

        loop {
            let n = limited
                .read(&mut chunk)
                .map_err(|e| ArchiveError::CorruptZip(format!("{clean_path}: {e}")))?;
            if n == 0 {
                break;
            }
            if buf.len().saturating_add(n) > remaining {
                return Err(ArchiveError::UncompressedSizeExceeded {
                    limit: limits.max_uncompressed_bytes,
                });
            }
            buf.extend_from_slice(&chunk[..n]);

            if buf.len() > limits.ratio_check_min_bytes {
                let ratio_exceeded = compressed_size == 0
                    || (buf.len() as u64)
                        > compressed_size.saturating_mul(limits.max_compression_ratio);
                if ratio_exceeded {
                    return Err(ArchiveError::ZipBomb { path: clean_path });
                }
            }
        }

        total_read = total_read.saturating_add(buf.len());
        let sha256 = sha256_hex(&buf);
        out.push(ExtractedZipVpk {
            archive_path: clean_path,
            bytes: buf,
            sha256,
        });
    }

    Ok(out)
}

/// Opens an untrusted VPK byte buffer strictly in memory (inline-only `0x7FFF`, path & bounds
/// checks, zero `/tmp` writes), classifies it with `synclock_safety::classifier::classify_vpk`,
/// and builds a deterministic single-hero inline VPK v2 containing strictly `target_hero_slug`'s files.
pub fn slice_vpk_bytes_for_hero(
    vpk_bytes: &[u8],
    catalog: &HeroCatalog,
    target_hero_slug: &str,
    limits: &ArchiveLimits,
) -> Result<SlicedVpkResult, ArchiveError> {
    if !vpk_bytes.starts_with(&VPK_MAGIC) {
        return Err(ArchiveError::InvalidVpk(
            "missing VPK v2 magic (0x55AA1234)".into(),
        ));
    }
    if vpk_bytes.len() > limits.max_uncompressed_bytes {
        return Err(ArchiveError::OversizedPayload {
            actual: vpk_bytes.len(),
            limit: limits.max_uncompressed_bytes,
        });
    }

    let vpk = match VpkArchive::open_untrusted_inline_from_bytes(
        vpk_bytes.to_vec(),
        limits.max_uncompressed_bytes,
    ) {
        Ok(v) => v,
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("references external archive") {
                return Err(ArchiveError::SplitMultiChunkVpk);
            }
            return Err(ArchiveError::InvalidVpk(msg));
        }
    };

    let cls = classify_vpk(catalog, &vpk).map_err(|e| ArchiveError::InvalidVpk(e.to_string()))?;
    let Some(summary) = cls.heroes.get(target_hero_slug) else {
        return Err(ArchiveError::HeroNotFound {
            hero_slug: target_hero_slug.to_string(),
        });
    };

    let mut all_paths: Vec<&str> = Vec::new();
    for list in [
        &summary.model_files,
        &summary.material_files,
        &summary.texture_files,
        &summary.sound_files,
        &summary.particle_files,
        &summary.other_files,
    ] {
        for p in list {
            all_paths.push(p.as_str());
        }
    }
    all_paths.sort_unstable();
    all_paths.dedup();
    if all_paths.is_empty() {
        return Err(ArchiveError::HeroNotFound {
            hero_slug: target_hero_slug.to_string(),
        });
    }

    let mut specs = Vec::with_capacity(all_paths.len());
    let mut inline_data = Vec::new();
    for p in &all_paths {
        let bytes = vpk
            .read_entry(p)
            .map_err(|e| ArchiveError::InvalidVpk(e.to_string()))?;
        if inline_data.len().saturating_add(bytes.len()) > limits.max_final_slice_bytes {
            return Err(ArchiveError::SlicedVpkOversized {
                actual: inline_data.len().saturating_add(bytes.len()),
                limit: limits.max_final_slice_bytes,
            });
        }
        let offset = u32::try_from(inline_data.len())
            .map_err(|_| ArchiveError::InvalidVpk("hero slice exceeds 4 GiB".into()))?;
        let len = u32::try_from(bytes.len())
            .map_err(|_| ArchiveError::InvalidVpk("hero file exceeds 4 GiB".into()))?;
        specs.push(VpkDirSpec {
            path: (*p).to_string(),
            crc32: crc32(&bytes),
            archive_index: VPK_INLINE_ARCHIVE,
            entry_offset: offset,
            entry_length: len,
        });
        inline_data.extend_from_slice(&bytes);
    }

    let sliced_vpk_bytes = build_vpk_v2_dir(&specs, &inline_data)
        .map_err(|e| ArchiveError::InvalidVpk(e.to_string()))?;
    if sliced_vpk_bytes.len() > limits.max_final_slice_bytes {
        return Err(ArchiveError::SlicedVpkOversized {
            actual: sliced_vpk_bytes.len(),
            limit: limits.max_final_slice_bytes,
        });
    }

    let sliced_sha256 = sha256_hex(&sliced_vpk_bytes);
    let already_clean_single_hero = cls.heroes.len() == 1
        && cls.global_only_entries == 0
        && cls.unclassified_entries == 0
        && vpk_bytes.len() <= limits.max_final_slice_bytes;

    Ok(SlicedVpkResult {
        sliced_vpk_bytes,
        sliced_sha256,
        already_clean_single_hero,
        hero_file_count: all_paths.len(),
    })
}

/// Inspects an untrusted downloaded payload (direct `.vpk`, `.zip`, `.7z`, `.rar`, etc.) by magic
/// bytes, extracts and isolates `target_hero_slug`'s files into a validated single-hero inline
/// VPK v2, and checks SHA-256 binding against `expected_sha256` when supplied.
pub fn extract_hero_slice_from_payload(
    raw_bytes: &[u8],
    catalog: &HeroCatalog,
    target_hero_slug: &str,
    expected_sha256: Option<&str>,
    limits: &ArchiveLimits,
) -> Result<ResolvedPeerPayload, ArchiveError> {
    if raw_bytes.len() > limits.max_compressed_bytes {
        return Err(ArchiveError::OversizedPayload {
            actual: raw_bytes.len(),
            limit: limits.max_compressed_bytes,
        });
    }

    let format = detect_payload_format(raw_bytes);
    match format {
        PayloadFormat::SyncBundle => Err(ArchiveError::UnsupportedArchiveFormat { format: "sync" }),
        PayloadFormat::SevenZip => Err(ArchiveError::UnsupportedArchiveFormat { format: "7z" }),
        PayloadFormat::Rar => Err(ArchiveError::UnsupportedArchiveFormat { format: "rar" }),
        PayloadFormat::Unknown => Err(ArchiveError::UnknownPayloadFormat),
        PayloadFormat::Vpk => {
            let raw_sha = sha256_hex(raw_bytes);
            let slice = slice_vpk_bytes_for_hero(raw_bytes, catalog, target_hero_slug, limits)?;
            match expected_sha256 {
                Some(exp) if exp == raw_sha => {
                    if slice.already_clean_single_hero {
                        Ok(ResolvedPeerPayload {
                            source_format: PayloadFormat::Vpk,
                            vpk_bytes: raw_bytes.to_vec(),
                            vpk_sha256: raw_sha,
                            hash_match: Some(HashMatchKind::FinalVpkBytes),
                            selected_archive_entry: None,
                        })
                    } else {
                        Ok(ResolvedPeerPayload {
                            source_format: PayloadFormat::Vpk,
                            vpk_bytes: slice.sliced_vpk_bytes,
                            vpk_sha256: slice.sliced_sha256,
                            hash_match: Some(HashMatchKind::RawVpkBytes),
                            selected_archive_entry: None,
                        })
                    }
                }
                Some(exp) if exp == slice.sliced_sha256 => Ok(ResolvedPeerPayload {
                    source_format: PayloadFormat::Vpk,
                    vpk_bytes: slice.sliced_vpk_bytes,
                    vpk_sha256: slice.sliced_sha256,
                    hash_match: Some(HashMatchKind::FinalVpkBytes),
                    selected_archive_entry: None,
                }),
                Some(_) => Ok(ResolvedPeerPayload {
                    source_format: PayloadFormat::Vpk,
                    vpk_bytes: slice.sliced_vpk_bytes,
                    vpk_sha256: slice.sliced_sha256,
                    hash_match: None,
                    selected_archive_entry: None,
                }),
                None => Ok(ResolvedPeerPayload {
                    source_format: PayloadFormat::Vpk,
                    vpk_bytes: slice.sliced_vpk_bytes,
                    vpk_sha256: slice.sliced_sha256,
                    hash_match: Some(HashMatchKind::Unchecked),
                    selected_archive_entry: None,
                }),
            }
        }
        PayloadFormat::Zip => {
            let zip_sha = sha256_hex(raw_bytes);
            let extracted = inspect_zip_vpk_entries(raw_bytes, limits)?;

            let mut candidates: Vec<(ExtractedZipVpk, SlicedVpkResult)> = Vec::new();
            let mut saw_split_chunk = false;
            let mut saw_any_valid_vpk = false;
            let mut saw_oversized: Option<ArchiveError> = None;
            let mut last_invalid_err: Option<ArchiveError> = None;

            for entry in extracted {
                if !entry.bytes.starts_with(&VPK_MAGIC) {
                    if looks_like_split_vpk_chunk_name(&entry.archive_path) {
                        saw_split_chunk = true;
                    } else {
                        last_invalid_err = Some(ArchiveError::InvalidVpk(format!(
                            "ZIP entry '{}' is not a valid VPK v2 archive",
                            entry.archive_path
                        )));
                    }
                    continue;
                }

                match slice_vpk_bytes_for_hero(&entry.bytes, catalog, target_hero_slug, limits) {
                    Ok(slice) => {
                        saw_any_valid_vpk = true;
                        candidates.push((entry, slice));
                    }
                    Err(ArchiveError::SplitMultiChunkVpk) => {
                        saw_split_chunk = true;
                    }
                    Err(ArchiveError::HeroNotFound { .. }) => {
                        saw_any_valid_vpk = true;
                    }
                    Err(err @ ArchiveError::SlicedVpkOversized { .. }) => {
                        // Continue scanning remaining VPK variants in multi-variant ZIPs (AGT-M4).
                        saw_oversized = Some(err);
                    }
                    Err(err) => {
                        last_invalid_err = Some(err);
                    }
                }
            }

            if candidates.is_empty() {
                if let Some(err) = saw_oversized {
                    return Err(err);
                }
                if saw_split_chunk && !saw_any_valid_vpk {
                    return Err(ArchiveError::SplitMultiChunkVpk);
                }
                if saw_any_valid_vpk {
                    return Err(ArchiveError::HeroNotFound {
                        hero_slug: target_hero_slug.to_string(),
                    });
                }
                if let Some(err) = last_invalid_err {
                    return Err(err);
                }
                return Err(ArchiveError::NoVpkInArchive);
            }

            // Sort deterministically: clean single-hero VPK first, shallowest path next, then path name.
            candidates.sort_by(|(a_entry, a_slice), (b_entry, b_slice)| {
                let a_depth = a_entry.archive_path.matches('/').count();
                let b_depth = b_entry.archive_path.matches('/').count();
                (!a_slice.already_clean_single_hero)
                    .cmp(&(!b_slice.already_clean_single_hero))
                    .then_with(|| a_depth.cmp(&b_depth))
                    .then_with(|| a_entry.archive_path.cmp(&b_entry.archive_path))
            });

            if let Some(exp) = expected_sha256 {
                // 1. Exact deterministic hero-slice SHA-256 match.
                if let Some(pos) = candidates
                    .iter()
                    .position(|(_, slice)| slice.sliced_sha256 == exp)
                {
                    let (entry, slice) = candidates.swap_remove(pos);
                    return Ok(ResolvedPeerPayload {
                        source_format: PayloadFormat::Zip,
                        vpk_bytes: slice.sliced_vpk_bytes,
                        vpk_sha256: slice.sliced_sha256,
                        hash_match: Some(HashMatchKind::FinalVpkBytes),
                        selected_archive_entry: Some(entry.archive_path),
                    });
                }

                // 2. Exact inner raw VPK SHA-256 match.
                if let Some(pos) = candidates.iter().position(|(entry, _)| entry.sha256 == exp) {
                    let (entry, slice) = candidates.swap_remove(pos);
                    if slice.already_clean_single_hero {
                        return Ok(ResolvedPeerPayload {
                            source_format: PayloadFormat::Zip,
                            vpk_bytes: entry.bytes,
                            vpk_sha256: entry.sha256,
                            hash_match: Some(HashMatchKind::FinalVpkBytes),
                            selected_archive_entry: Some(entry.archive_path),
                        });
                    }
                    return Ok(ResolvedPeerPayload {
                        source_format: PayloadFormat::Zip,
                        vpk_bytes: slice.sliced_vpk_bytes,
                        vpk_sha256: slice.sliced_sha256,
                        hash_match: Some(HashMatchKind::RawVpkBytes),
                        selected_archive_entry: Some(entry.archive_path),
                    });
                }

                // 3. Outer ZIP archive SHA-256 match.
                let (entry, slice) = candidates.remove(0);
                let hash_match = if zip_sha == exp {
                    Some(HashMatchKind::OuterArchiveBytes)
                } else {
                    None
                };
                Ok(ResolvedPeerPayload {
                    source_format: PayloadFormat::Zip,
                    vpk_bytes: slice.sliced_vpk_bytes,
                    vpk_sha256: slice.sliced_sha256,
                    hash_match,
                    selected_archive_entry: Some(entry.archive_path),
                })
            } else {
                let (entry, slice) = candidates.remove(0);
                Ok(ResolvedPeerPayload {
                    source_format: PayloadFormat::Zip,
                    vpk_bytes: slice.sliced_vpk_bytes,
                    vpk_sha256: slice.sliced_sha256,
                    hash_match: Some(HashMatchKind::Unchecked),
                    selected_archive_entry: Some(entry.archive_path),
                })
            }
        }
    }
}
