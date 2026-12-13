//! Persistent disk cache for `LocalModLibrary::scan_with_cache`.
//!
//! Stores per-VPK classification and safety validation outcomes in `<cache_dir>/scan_cache.json`
//! keyed by normalized VPK path + `(file_size, mtime_secs, mtime_nanos, dir_fingerprint)`.
//!
//! Reading only the VPK header + directory tree (+ up to 8 KiB payload head/tail sample) avoids
//! reading gigabytes of inline VPK payloads on warm startups while remaining sensitive to
//! directory, CRC, metadata, and payload modifications.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use glamour_safety::classifier::HeroSliceSummary;
use glamour_safety::validator::SafetyPolicy;
use glamour_vrf::hero_catalog::HeroCatalog;
use glamour_vrf::sound_switch::HeroSoundSlotPlan;
use glamour_vrf::vpk::{
    VPK_INLINE_ARCHIVE, VPK_SIGNATURE, VPK_TERMINATOR, VpkArchive, VpkEntry, normalize_path,
};

pub(crate) const SCAN_CACHE_SCHEMA_VERSION: u32 = 2;
pub(crate) const SCAN_CACHE_FILENAME: &str = "scan_cache.json";
const SAFETY_RULES_VERSION: &str = "glamour-safety-rules-v3";
const PAYLOAD_SAMPLE_BYTES: u64 = 4096;
const MAX_VPK_TREE_SIZE_BYTES: usize = 64 * 1024 * 1024;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct CachedHeroSliceSummary {
    pub hero_slug: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub material_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub texture_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sound_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub particle_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_files: Vec<String>,
    pub total_bytes: u64,
}

impl From<&HeroSliceSummary> for CachedHeroSliceSummary {
    fn from(s: &HeroSliceSummary) -> Self {
        Self {
            hero_slug: s.hero_slug.clone(),
            model_files: s.model_files.clone(),
            material_files: s.material_files.clone(),
            texture_files: s.texture_files.clone(),
            sound_files: s.sound_files.clone(),
            particle_files: s.particle_files.clone(),
            other_files: s.other_files.clone(),
            total_bytes: s.total_bytes,
        }
    }
}

impl From<CachedHeroSliceSummary> for HeroSliceSummary {
    fn from(s: CachedHeroSliceSummary) -> Self {
        Self {
            hero_slug: s.hero_slug,
            model_files: s.model_files,
            material_files: s.material_files,
            texture_files: s.texture_files,
            sound_files: s.sound_files,
            particle_files: s.particle_files,
            other_files: s.other_files,
            total_bytes: s.total_bytes,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct CachedHeroOutcome {
    pub hero_slug: String,
    pub slice_sha256: String,
    pub slice_byte_size: u64,
    pub skin_byte_size: u64,
    pub audio_byte_size: u64,
    pub has_visuals: bool,
    pub has_audio: bool,
    pub safety_ok: bool,
    pub skin_safety_ok: bool,
    pub audio_safety_ok: bool,
    pub corrupt: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safety_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub safety_notes: Vec<String>,
    pub summary: CachedHeroSliceSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct CachedVpkEntry {
    pub file_size: u64,
    pub mtime_secs: i64,
    pub mtime_nanos: u32,
    pub dir_fingerprint: String,
    pub vpk_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedded_title: Option<String>,
    pub hero_count_raw: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub heroes: Vec<CachedHeroOutcome>,
}

impl CachedVpkEntry {
    pub(crate) fn matches_probe(&self, probe: &VpkFileProbe) -> bool {
        self.file_size == probe.file_size
            && self.mtime_secs == probe.mtime_secs
            && self.mtime_nanos == probe.mtime_nanos
            && self.dir_fingerprint == probe.dir_fingerprint
    }

    pub(crate) fn is_well_formed(&self, catalog: &HeroCatalog) -> bool {
        if !is_hex_sha256(&self.vpk_sha256) {
            return false;
        }
        for hero in &self.heroes {
            if hero.hero_slug.is_empty()
                || hero.hero_slug != hero.summary.hero_slug
                || (!hero.has_visuals && !hero.has_audio)
                || !is_hex_sha256(&hero.slice_sha256)
                || catalog.get(&hero.hero_slug).is_none()
            {
                return false;
            }
        }
        true
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ScanCacheFile {
    pub schema_version: u32,
    pub policy_fingerprint: String,
    pub catalog_fingerprint: String,
    pub entries: BTreeMap<String, CachedVpkEntry>,
}

impl ScanCacheFile {
    pub(crate) fn new(policy_fingerprint: String, catalog_fingerprint: String) -> Self {
        Self {
            schema_version: SCAN_CACHE_SCHEMA_VERSION,
            policy_fingerprint,
            catalog_fingerprint,
            entries: BTreeMap::new(),
        }
    }

    /// Loads and validates `<cache_dir>/scan_cache.json`.
    /// Returns `(cache, loaded_valid)`: when missing, corrupt, or fingerprint-mismatched,
    /// returns an empty fresh cache with `loaded_valid = false` and never errors.
    pub(crate) fn load_or_empty(
        cache_dir: &Path,
        policy_fingerprint: String,
        catalog_fingerprint: String,
    ) -> (Self, bool) {
        let path = cache_dir.join(SCAN_CACHE_FILENAME);
        let Ok(bytes) = std::fs::read(&path) else {
            return (Self::new(policy_fingerprint, catalog_fingerprint), false);
        };
        let Ok(parsed) = serde_json::from_slice::<Self>(&bytes) else {
            return (Self::new(policy_fingerprint, catalog_fingerprint), false);
        };
        if parsed.schema_version != SCAN_CACHE_SCHEMA_VERSION
            || parsed.policy_fingerprint != policy_fingerprint
            || parsed.catalog_fingerprint != catalog_fingerprint
        {
            return (Self::new(policy_fingerprint, catalog_fingerprint), false);
        }
        (parsed, true)
    }

    /// Atomically writes `<cache_dir>/scan_cache.json` via a unique temp file + rename.
    pub(crate) fn save_atomic(&self, cache_dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(cache_dir)?;
        let bytes = serde_json::to_vec(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(
            "{SCAN_CACHE_FILENAME}.tmp.{}.{seq}",
            std::process::id()
        );
        let tmp_path = cache_dir.join(tmp_name);
        let final_path = cache_dir.join(SCAN_CACHE_FILENAME);

        let write_result = (|| -> std::io::Result<()> {
            let mut file = File::create(&tmp_path)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&tmp_path, &final_path)?;
            Ok(())
        })();

        if write_result.is_err() {
            let _ = std::fs::remove_file(&tmp_path);
        }
        write_result
    }

    /// Drops stale cache entries that live inside `dir_prefixes` and were not observed in `seen_keys`.
    /// Returns `true` if any entry was removed.
    pub(crate) fn prune_unseen_in_dirs(
        &mut self,
        dir_prefixes: &[String],
        seen_keys: &BTreeSet<String>,
    ) -> bool {
        let before = self.entries.len();
        self.entries.retain(|k, _| {
            if seen_keys.contains(k) {
                return true;
            }
            !dir_prefixes.iter().any(|prefix| {
                k.strip_prefix(prefix.as_str())
                    .is_some_and(|rest| !rest.is_empty() && !rest.contains('/'))
            })
        });
        self.entries.len() != before
    }
}

/// Lightweight header+tree probe of a single `.vpk` file without reading inline payload bytes.
pub(crate) struct VpkFileProbe {
    pub dir_path: PathBuf,
    pub cache_key: String,
    pub file_size: u64,
    pub mtime: Option<SystemTime>,
    pub mtime_secs: i64,
    pub mtime_nanos: u32,
    pub dir_fingerprint: String,
    version: u32,
    hdr_size: usize,
    tree_end: u64,
    header_and_tree: Vec<u8>,
}

impl VpkFileProbe {
    /// Materializes a [`VpkArchive`] directly from the already-read header and directory tree
    /// bytes without re-reading the file from disk.
    pub(crate) fn into_archive(self) -> glamour_vrf::Result<VpkArchive> {
        let entries = parse_vpk_tree(&self.header_and_tree[self.hdr_size..])?;
        let data_limit = if self.version == 2 && self.header_and_tree.len() >= 16 {
            let data_size = u32::from_le_bytes(
                self.header_and_tree[12..16].try_into().unwrap(),
            ) as u64;
            self.tree_end.checked_add(data_size)
        } else {
            None
        };
        Ok(VpkArchive {
            dir_path: self.dir_path,
            version: self.version,
            tree_end: self.tree_end,
            data_limit,
            entries,
        })
    }
}

fn strip_windows_verbatim_str(s: &str) -> String {
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        if rest.len() >= 4
            && rest.as_bytes()[..3].eq_ignore_ascii_case(b"unc")
            && matches!(rest.as_bytes()[3], b'\\' | b'/')
        {
            return format!(r"\\{}", &rest[4..]);
        }
        let b = rest.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            return rest.to_string();
        }
    }
    s.to_string()
}

/// Normalizes a VPK file path into a stable cache map key (`canonical_parent/file_name`, `/` separators).
/// Preserves the symlink entry name inside `addons/` or `library/` while resolving relative parent dirs.
pub(crate) fn normalize_cache_path(path: &Path) -> String {
    let resolved = match (path.parent(), path.file_name()) {
        (Some(parent), Some(fname)) if !parent.as_os_str().is_empty() => {
            match std::fs::canonicalize(parent) {
                Ok(canon_parent) => canon_parent.join(fname),
                Err(_) => path.to_path_buf(),
            }
        }
        _ => std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()),
    };
    let s = strip_windows_verbatim_str(&resolved.to_string_lossy()).replace('\\', "/");
    #[cfg(target_os = "windows")]
    {
        s.to_ascii_lowercase()
    }
    #[cfg(not(target_os = "windows"))]
    {
        s
    }
}

/// Normalizes a directory path with a trailing `/` matching [`normalize_cache_path`] prefixes.
pub(crate) fn normalize_dir_prefix(dir: &Path) -> String {
    let resolved = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let mut s = strip_windows_verbatim_str(&resolved.to_string_lossy()).replace('\\', "/");
    #[cfg(target_os = "windows")]
    {
        s = s.to_ascii_lowercase();
    }
    if !s.ends_with('/') {
        s.push('/');
    }
    s
}

/// Computes a deterministic SHA-256 fingerprint covering every [`SafetyPolicy`] field
/// plus the safety rules version.
pub(crate) fn compute_policy_fingerprint(policy: &SafetyPolicy) -> String {
    let SafetyPolicy {
        max_bundle_bytes,
        min_model_height_ratio,
        max_model_height_ratio,
        max_model_horiz_ratio,
        min_model_vertices,
        max_model_vertices,
        max_model_drawcalls,
        min_material_opacity,
        max_texture_dim,
        max_total_vram_bytes,
        max_audio_rms_dbfs,
        max_audio_duration_ratio,
        max_audio_duration_secs,
        max_loop_audio_duration_secs,
    } = *policy;

    let mut hasher = Sha256::new();
    hasher.update(b"glamour-policy-fp-v1\0");
    hasher.update(SAFETY_RULES_VERSION.as_bytes());
    hasher.update([0]);
    hasher.update(env!("CARGO_PKG_VERSION").as_bytes());
    hasher.update([0]);

    hasher.update((max_bundle_bytes as u64).to_le_bytes());
    hasher.update(canon_f32_bits(min_model_height_ratio).to_le_bytes());
    hasher.update(canon_f32_bits(max_model_height_ratio).to_le_bytes());
    hasher.update(canon_f32_bits(max_model_horiz_ratio).to_le_bytes());
    hasher.update(min_model_vertices.to_le_bytes());
    hasher.update(max_model_vertices.to_le_bytes());
    hasher.update((max_model_drawcalls as u64).to_le_bytes());
    hasher.update(canon_f64_bits(min_material_opacity).to_le_bytes());
    hasher.update(max_texture_dim.to_le_bytes());
    hasher.update(max_total_vram_bytes.to_le_bytes());
    hasher.update(canon_f64_bits(max_audio_rms_dbfs).to_le_bytes());
    hasher.update(canon_f64_bits(max_audio_duration_ratio).to_le_bytes());
    hasher.update(canon_f64_bits(max_audio_duration_secs).to_le_bytes());
    hasher.update(canon_f64_bits(max_loop_audio_duration_secs).to_le_bytes());

    format_hex(&hasher.finalize())
}

/// Computes a deterministic SHA-256 fingerprint covering the stock VPK directory metadata,
/// every hero in [`HeroCatalog`] (slugs, IDs, roots, owned assets, CRCs, prefixes), and all
/// [`HeroSoundSlotPlan`] mappings.
pub(crate) fn compute_catalog_fingerprint(
    stock: &VpkArchive,
    catalog: &HeroCatalog,
    sound_plans: &BTreeMap<String, HeroSoundSlotPlan>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"glamour-catalog-fp-v2\0");
    hasher.update(stock.version.to_le_bytes());
    hasher.update(stock.tree_end.to_le_bytes());
    hasher.update((stock.entries.len() as u64).to_le_bytes());
    hasher.update((catalog.heroes.len() as u64).to_le_bytes());
    hasher.update((catalog.asset_owners.len() as u64).to_le_bytes());

    let hash_asset = |h: &mut Sha256, root: Option<&str>| match root {
        Some(p) => {
            h.update([1u8]);
            h.update((p.len() as u64).to_le_bytes());
            h.update(p.as_bytes());
            if let Some(entry) = stock.entries.get(p) {
                h.update([1u8]);
                h.update(entry.crc32.to_le_bytes());
                h.update(entry.entry_length.to_le_bytes());
                h.update((entry.preload.len() as u64).to_le_bytes());
            } else {
                h.update([0u8]);
            }
        }
        None => h.update([0u8]),
    };

    // A stock material can switch textures, or a clip can change duration, without
    // changing a root path, its CRC or the total number of owned assets.
    let mut owned_assets: Vec<_> = catalog.asset_owners.iter().collect();
    owned_assets.sort_unstable_by_key(|(path, _)| *path);
    for (path, owners) in owned_assets {
        hash_asset(&mut hasher, Some(path));
        hasher.update((owners.len() as u64).to_le_bytes());
        for slug in owners {
            hasher.update((slug.len() as u64).to_le_bytes());
            hasher.update(slug.as_bytes());
        }
    }

    for (slug, info) in &catalog.heroes {
        hasher.update((slug.len() as u64).to_le_bytes());
        hasher.update(slug.as_bytes());
        hasher.update(info.hero_id.to_le_bytes());
        hasher.update((info.key.len() as u64).to_le_bytes());
        hasher.update(info.key.as_bytes());
        hash_asset(&mut hasher, info.roots.model_vmdl_c.as_deref());
        hash_asset(&mut hasher, info.roots.hero_soundevents_c.as_deref());
        hash_asset(&mut hasher, info.roots.vo_soundevents_c.as_deref());
        hasher.update((info.dir_prefixes.len() as u64).to_le_bytes());
        for prefix in &info.dir_prefixes {
            hasher.update((prefix.len() as u64).to_le_bytes());
            hasher.update(prefix.as_bytes());
        }
    }

    hasher.update((sound_plans.len() as u64).to_le_bytes());
    for (slug, plan) in sound_plans {
        hasher.update((slug.len() as u64).to_le_bytes());
        hasher.update(slug.as_bytes());
        hasher.update([plan.voice.is_some() as u8]);
        for plan in std::iter::once(plan).chain(plan.voice.as_deref()) {
            hasher.update((plan.soundevents_path_c.len() as u64).to_le_bytes());
            hasher.update(plan.soundevents_path_c.as_bytes());
            hasher.update((plan.stock_to_slot_stem.len() as u64).to_le_bytes());
            for (stock_logical, stem) in &plan.stock_to_slot_stem {
                hasher.update((stock_logical.len() as u64).to_le_bytes());
                hasher.update(stock_logical.as_bytes());
                hasher.update((stem.len() as u64).to_le_bytes());
                hasher.update(stem.as_bytes());
            }
        }
    }

    format_hex(&hasher.finalize())
}

/// Validates a VPK file's header and directory tree without reading inline payload bytes.
pub(crate) fn validate_vpk_dir_header(path: &Path) -> glamour_vrf::Result<()> {
    let (_version, hdr_size, _tree_end, _file_size, _file, header_and_tree) =
        read_vpk_header_and_tree(path)?;
    validate_tree_and_collect_external_chunks(&header_and_tree[hdr_size..])?;
    Ok(())
}

/// Opens a [`VpkArchive`] by reading only its header and directory tree from disk (skipping
/// inline payload bytes so multi-hundred-MiB VPKs open in <1ms).
#[cfg(test)]
pub(crate) fn open_vpk_dir_only(path: &Path) -> glamour_vrf::Result<VpkArchive> {
    probe_vpk_file(path)?.into_archive()
}

/// Reads metadata, VPK header, directory tree, and a lightweight head/tail payload sample
/// (plus referenced external chunk metadata when multi-file) to compute a fast `dir_fingerprint`.
pub(crate) fn probe_vpk_file(path: &Path) -> glamour_vrf::Result<VpkFileProbe> {
    let meta = std::fs::metadata(path)?;
    let mtime = meta.modified().ok();
    let (mtime_secs, mtime_nanos) = mtime.map(system_time_to_epoch).unwrap_or((0, 0));

    let (version, hdr_size, tree_end, file_size, mut f, header_and_tree) =
        read_vpk_header_and_tree(path)?;
    let external_chunks =
        validate_tree_and_collect_external_chunks(&header_and_tree[hdr_size..])?;

    let mut hasher = Sha256::new();
    hasher.update(b"glamour-vpk-fp-v1\0");
    hasher.update(file_size.to_le_bytes());
    hasher.update((header_and_tree.len() as u64).to_le_bytes());
    hasher.update(&header_and_tree);

    // Hash at most 8 KiB of inline payload (full payload for small files, first + last 4 KiB
    // for large files including any VPK v2 MD5/signature footer).
    if file_size > tree_end {
        let payload_len = file_size - tree_end;
        if payload_len <= PAYLOAD_SAMPLE_BYTES * 2 {
            let mut buf = vec![0u8; payload_len as usize];
            f.read_exact(&mut buf)?;
            hasher.update([1u8]);
            hasher.update((buf.len() as u64).to_le_bytes());
            hasher.update(&buf);
        } else {
            let mut head = [0u8; PAYLOAD_SAMPLE_BYTES as usize];
            f.read_exact(&mut head)?;
            let mut tail = [0u8; PAYLOAD_SAMPLE_BYTES as usize];
            f.seek(SeekFrom::Start(file_size - PAYLOAD_SAMPLE_BYTES))?;
            f.read_exact(&mut tail)?;
            hasher.update([2u8]);
            hasher.update(head);
            hasher.update(tail);
        }
    } else {
        hasher.update([0u8]);
    }

    // For multi-file VPKs referencing external chunk files (`pakNN_000.vpk`, etc.), fold
    // each chunk's size and mtime into the fingerprint so chunk updates invalidate the cache.
    hasher.update((external_chunks.len() as u64).to_le_bytes());
    for chunk_idx in external_chunks {
        hasher.update(chunk_idx.to_le_bytes());
        if let Some(chunk_path) = chunk_file_path(path, chunk_idx)
            && let Ok(cmeta) = std::fs::metadata(&chunk_path)
        {
            let (cs, cn) = cmeta
                .modified()
                .ok()
                .map(system_time_to_epoch)
                .unwrap_or((0, 0));
            hasher.update([1u8]);
            hasher.update(cmeta.len().to_le_bytes());
            hasher.update(cs.to_le_bytes());
            hasher.update(cn.to_le_bytes());
        } else {
            hasher.update([0u8]);
        }
    }

    Ok(VpkFileProbe {
        dir_path: path.to_path_buf(),
        cache_key: normalize_cache_path(path),
        file_size,
        mtime,
        mtime_secs,
        mtime_nanos,
        dir_fingerprint: format_hex(&hasher.finalize()),
        version,
        hdr_size,
        tree_end,
        header_and_tree,
    })
}

fn read_vpk_header_and_tree(
    path: &Path,
) -> glamour_vrf::Result<(u32, usize, u64, u64, File, Vec<u8>)> {
    let mut f = File::open(path)?;
    let file_size = f.metadata()?.len();
    if file_size < 12 {
        return Err(glamour_vrf::Error::InvalidVpk(
            "file shorter than 12-byte header".into(),
        ));
    }

    let mut hdr12 = [0u8; 12];
    f.read_exact(&mut hdr12)?;
    let sig = u32::from_le_bytes(hdr12[0..4].try_into().unwrap());
    if sig != VPK_SIGNATURE {
        return Err(glamour_vrf::Error::InvalidVpk(format!(
            "bad signature 0x{sig:08x}, expected 0x{VPK_SIGNATURE:08x}"
        )));
    }
    let version = u32::from_le_bytes(hdr12[4..8].try_into().unwrap());
    let tree_size = u32::from_le_bytes(hdr12[8..12].try_into().unwrap()) as usize;
    if tree_size > MAX_VPK_TREE_SIZE_BYTES {
        return Err(glamour_vrf::Error::InvalidVpk(format!(
            "VPK directory tree_size {tree_size} exceeds {MAX_VPK_TREE_SIZE_BYTES} byte cap"
        )));
    }

    let hdr_size = match version {
        1 => 12usize,
        2 => 28usize,
        v => {
            return Err(glamour_vrf::Error::InvalidVpk(format!(
                "unsupported VPK version {v}"
            )));
        }
    };
    let tree_end_usize = hdr_size
        .checked_add(tree_size)
        .ok_or_else(|| glamour_vrf::Error::InvalidVpk("tree_size overflow".into()))?;
    if file_size < tree_end_usize as u64 {
        return Err(glamour_vrf::Error::InvalidVpk(
            "truncated directory tree".into(),
        ));
    }

    let mut header_and_tree = vec![0u8; tree_end_usize];
    header_and_tree[..12].copy_from_slice(&hdr12);
    f.read_exact(&mut header_and_tree[12..])?;

    Ok((
        version,
        hdr_size,
        tree_end_usize as u64,
        file_size,
        f,
        header_and_tree,
    ))
}

fn validate_tree_and_collect_external_chunks(
    tree: &[u8],
) -> glamour_vrf::Result<BTreeSet<u16>> {
    let mut cursor = 0usize;
    let mut external_chunks = BTreeSet::new();

    loop {
        if skip_cstr(tree, &mut cursor)? {
            break;
        }
        loop {
            if skip_cstr(tree, &mut cursor)? {
                break;
            }
            loop {
                if skip_cstr(tree, &mut cursor)? {
                    break;
                }
                if cursor + 18 > tree.len() {
                    return Err(glamour_vrf::Error::InvalidVpk(
                        "truncated directory entry".into(),
                    ));
                }
                let preload_len =
                    u16::from_le_bytes(tree[cursor + 4..cursor + 6].try_into().unwrap()) as usize;
                let archive_index =
                    u16::from_le_bytes(tree[cursor + 6..cursor + 8].try_into().unwrap());
                let term = u16::from_le_bytes(tree[cursor + 16..cursor + 18].try_into().unwrap());
                cursor += 18;
                if term != VPK_TERMINATOR {
                    return Err(glamour_vrf::Error::InvalidVpk(format!(
                        "bad entry terminator 0x{term:04x}"
                    )));
                }
                if cursor + preload_len > tree.len() {
                    return Err(glamour_vrf::Error::InvalidVpk(
                        "truncated preload bytes".into(),
                    ));
                }
                cursor += preload_len;
                if archive_index != VPK_INLINE_ARCHIVE {
                    external_chunks.insert(archive_index);
                }
            }
        }
    }

    Ok(external_chunks)
}

fn parse_vpk_tree(tree: &[u8]) -> glamour_vrf::Result<BTreeMap<String, VpkEntry>> {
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
                    return Err(glamour_vrf::Error::InvalidVpk(
                        "truncated directory entry".into(),
                    ));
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
                let term = u16::from_le_bytes(tree[cursor + 16..cursor + 18].try_into().unwrap());
                cursor += 18;
                if term != VPK_TERMINATOR {
                    return Err(glamour_vrf::Error::InvalidVpk(format!(
                        "bad entry terminator 0x{term:04x}"
                    )));
                }
                if cursor + preload_len > tree.len() {
                    return Err(glamour_vrf::Error::InvalidVpk(
                        "truncated preload bytes".into(),
                    ));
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

    Ok(entries)
}

fn skip_cstr(buf: &[u8], cursor: &mut usize) -> glamour_vrf::Result<bool> {
    let start = *cursor;
    while *cursor < buf.len() && buf[*cursor] != 0 {
        *cursor += 1;
    }
    if *cursor >= buf.len() {
        return Err(glamour_vrf::Error::InvalidVpk(
            "unterminated string in VPK tree".into(),
        ));
    }
    let empty = *cursor == start;
    *cursor += 1;
    Ok(empty)
}

fn read_cstr(buf: &[u8], cursor: &mut usize) -> glamour_vrf::Result<String> {
    let start = *cursor;
    while *cursor < buf.len() && buf[*cursor] != 0 {
        *cursor += 1;
    }
    if *cursor >= buf.len() {
        return Err(glamour_vrf::Error::InvalidVpk(
            "unterminated string in VPK tree".into(),
        ));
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

fn chunk_file_path(dir_path: &Path, archive_index: u16) -> Option<PathBuf> {
    glamour_vrf::vpk::resolve_chunk_file_path(dir_path, archive_index).ok()
}

fn system_time_to_epoch(t: SystemTime) -> (i64, u32) {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(e) => {
            let d = e.duration();
            let secs = d.as_secs() as i64;
            let nanos = d.subsec_nanos();
            if nanos == 0 {
                (-secs, 0)
            } else {
                (-secs - 1, 1_000_000_000 - nanos)
            }
        }
    }
}

fn canon_f32_bits(v: f32) -> u32 {
    if v == 0.0 { 0.0f32.to_bits() } else { v.to_bits() }
}

fn canon_f64_bits(v: f64) -> u64 {
    if v == 0.0 { 0.0f64.to_bits() } else { v.to_bits() }
}

fn is_hex_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn format_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}
