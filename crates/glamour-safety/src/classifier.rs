//! Automatic `game/citadel/addons/` VPK scanner and per-hero classifier.
//!
//! Walks every installed `.vpk` in `addons/`, classifies files as per-hero vs. global-only,
//! follows custom `.vmdl_c`/`.vmat_c` `RERL` references so non-standard custom texture paths
//! are attributed to the hero that uses them, and strips HUD/map/trooper/item/UI mods automatically.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use glamour_vrf::hero_catalog::{HeroCatalog, is_shared_global_asset};
use glamour_vrf::kv3_ast::Kv3Document;
use glamour_vrf::remap::SLOT_MESH_COUNT;
use glamour_vrf::vpk::{VPK_INLINE_ARCHIVE, VpkArchive, normalize_path};
use glamour_vrf::vrf::VrfResource;

use crate::Result;
use crate::validator::is_safe_asset_path;

#[derive(Debug, Clone, Default)]
pub struct HeroSliceSummary {
    pub hero_slug: String,
    pub model_files: Vec<String>,
    pub material_files: Vec<String>,
    pub texture_files: Vec<String>,
    pub sound_files: Vec<String>,
    pub particle_files: Vec<String>,
    pub other_files: Vec<String>,
    pub total_bytes: u64,
}

impl HeroSliceSummary {
    pub fn file_count(&self) -> usize {
        self.model_files.len()
            + self.material_files.len()
            + self.texture_files.len()
            + self.sound_files.len()
            + self.particle_files.len()
            + self.other_files.len()
    }

    pub fn has_visuals(&self) -> bool {
        !self.model_files.is_empty()
            || !self.material_files.is_empty()
            || !self.texture_files.is_empty()
            || !self.particle_files.is_empty()
    }

    pub fn has_audio(&self) -> bool {
        !self.sound_files.is_empty()
    }
}

#[derive(Debug, Clone)]
pub struct VpkClassification {
    pub vpk_path: PathBuf,
    pub vpk_sha256: String,
    pub total_entries: usize,
    pub global_only_entries: usize,
    pub unclassified_entries: usize,
    pub heroes: BTreeMap<String, HeroSliceSummary>,
}

/// Classifies a single `.vpk` archive into per-hero slices vs. global-only entries.
pub fn classify_vpk(catalog: &HeroCatalog, vpk: &VpkArchive) -> Result<VpkClassification> {
    let vpk_sha256 = vpk_archive_sha256(vpk)?;

    let mut per_file_heroes: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut global_only_entries = 0usize;

    // Pass 1: Direct ownership lookup (exact stock reverse index + hero folder prefixes).
    for path in vpk.entries.keys() {
        let norm = normalize_path(path);
        if !is_safe_asset_path(path) || is_global_path(&norm) {
            global_only_entries += 1;
            continue;
        }
        // A hero directory may also contain readmes, source files and other
        // unrelated content. Only compiled hero assets belong in a peer slice.
        if !matches!(
            norm.rsplit('.').next(),
            Some("vmdl_c" | "vmesh_c" | "vmat_c" | "vtex_c" | "vsnd_c" | "vsndevts_c" | "vpcf_c")
        ) {
            continue;
        }
        let owners = catalog.owners_of(&norm);
        if let [slug] = owners.as_slice()
            && (!is_dedicated_hero_folder_path(&norm)
                || catalog.get(slug).is_some_and(|hero| {
                    hero.dir_prefixes.iter().any(|prefix| norm.starts_with(prefix))
                        || hero.roots.hero_soundevents_c.as_deref() == Some(&norm)
                        || hero.roots.vo_soundevents_c.as_deref() == Some(&norm)
                }))
        {
            per_file_heroes
                .entry(norm)
                .or_default()
                .extend(owners);
        }
    }

    // Pass 2: Follow `RERL` inside any classified `.vmdl_c` / `.vmesh_c` / `.vmat_c` to attribute
    // custom-named meshes, materials, and textures inside the mod VPK to the owning hero(es),
    // and follow `.vsnd` references inside classified `.vsndevts_c` `DATA` blocks to attribute
    // custom-path hero audio clips to their owning hero(es).
    let initial_models_and_mats: Vec<(String, BTreeSet<String>)> = per_file_heroes
        .iter()
        .filter(|(p, _)| p.ends_with(".vmdl_c") || p.ends_with(".vmesh_c") || p.ends_with(".vmat_c"))
        .map(|(p, h)| (p.clone(), h.clone()))
        .collect();

    for (asset_path, owners) in initial_models_and_mats {
        propagate_rerl_owners(catalog, vpk, &asset_path, &owners, &mut per_file_heroes, 0);
    }

    let initial_soundevents: Vec<(String, BTreeSet<String>)> = per_file_heroes
        .iter()
        .filter(|(p, _)| p.ends_with(".vsndevts_c"))
        .map(|(p, h)| (p.clone(), h.clone()))
        .collect();

    for (se_path, owners) in initial_soundevents {
        propagate_soundevent_owners(catalog, vpk, &se_path, &owners, &mut per_file_heroes);
    }

    let mut heroes: BTreeMap<String, HeroSliceSummary> = BTreeMap::new();
    let mut unclassified_entries = 0usize;
    let hero_matched_files = per_file_heroes.len();
    let predominantly_global_pack =
        global_only_entries >= 50 && global_only_entries > hero_matched_files.saturating_mul(10);

    for (path, entry) in &vpk.entries {
        let norm = normalize_path(path);
        if !is_safe_asset_path(path) || is_global_path(&norm) {
            continue;
        }
        let Some(owners) = per_file_heroes.get(&norm).filter(|owners| owners.len() == 1) else {
            unclassified_entries += 1;
            continue;
        };
        let byte_size = entry.preload.len() as u64 + entry.entry_length as u64;
        for slug in owners {
            let summary = heroes
                .entry(slug.clone())
                .or_insert_with(|| HeroSliceSummary {
                    hero_slug: slug.clone(),
                    ..Default::default()
                });
            summary.total_bytes += byte_size;
            if norm.ends_with(".vmdl_c") || norm.ends_with(".vmesh_c") {
                summary.model_files.push(norm.clone());
            } else if norm.ends_with(".vmat_c") {
                summary.material_files.push(norm.clone());
            } else if norm.ends_with(".vtex_c") {
                summary.texture_files.push(norm.clone());
            } else if norm.ends_with(".vsnd_c") || norm.ends_with(".vsndevts_c") {
                summary.sound_files.push(norm.clone());
            } else if norm.ends_with(".vpcf_c") {
                summary.particle_files.push(norm.clone());
            }
        }
    }

    if predominantly_global_pack {
        heroes.retain(|_, summary| summary_has_dedicated_hero_path(summary));
    }

    Ok(VpkClassification {
        vpk_path: vpk.dir_path.clone(),
        vpk_sha256,
        total_entries: vpk.entries.len(),
        global_only_entries,
        unclassified_entries,
        heroes,
    })
}

/// Finds standalone and directory VPKs, ignoring disabled files and paired data chunks.
pub fn list_mod_vpks(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    let mut directories = BTreeSet::new();
    for entry in std::fs::read_dir(dir)?.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let Some(stem) = name.strip_suffix(".vpk") else { continue };
        if name.starts_with('.') || !path.is_file() {
            continue;
        }
        if let Some(prefix) = stem.strip_suffix("_dir") {
            directories.insert(prefix.to_string());
        }
        let base = stem.strip_suffix("_dir").unwrap_or(stem);
        if matches!(base.rsplit(['.', '_', '-', ' ']).next(), Some("disabled" | "bak" | "backup")) {
            continue;
        }
        paths.push(path);
    }
    paths.retain(|path| {
        let Some(stem) = path.file_stem() else { return false };
        let stem = stem.to_string_lossy();
        !stem.rsplit_once('_').is_some_and(|(prefix, idx)| {
            idx.len() >= 3 && idx.bytes().all(|b| b.is_ascii_digit())
                && directories.contains(&prefix.to_ascii_lowercase())
        })
    });
    Ok(paths)
}

/// Scans an entire `game/citadel/addons/` directory in Deadlock load order (`pak01`..`pak99`).
pub fn scan_addons_dir(
    catalog: &HeroCatalog,
    addons_dir: impl AsRef<Path>,
) -> Result<Vec<VpkClassification>> {
    let addons_dir = addons_dir.as_ref();
    if !addons_dir.exists() {
        return Ok(Vec::new());
    }
    let mut vpk_paths = list_mod_vpks(addons_dir)?;
    vpk_paths.sort_by(|a, b| {
        fn pak_sort_key(p: &Path) -> (u32, String) {
            let lower = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let num = lower
                .strip_prefix("pak")
                .and_then(|rest| rest.strip_suffix("_dir.vpk"))
                .and_then(|digits| digits.parse::<u32>().ok())
                .unwrap_or(u32::MAX);
            (num, lower)
        }
        pak_sort_key(a).cmp(&pak_sort_key(b))
    });

    let mut out = Vec::new();
    for path in vpk_paths {
        if let Ok(vpk) = VpkArchive::open(&path)
            && let Ok(cls) = classify_vpk(catalog, &vpk)
        {
            out.push(cls);
        }
    }
    Ok(out)
}

fn is_global_path(norm: &str) -> bool {
    is_shared_global_asset(norm)
        || norm.split('/').any(|part| matches!(part,
            "shared" | "items" | "troopers" | "hud" | "maps" | "music" | "ui"
        ))
}

// Dedicated folders and stock dependencies already had their owners resolved in pass 1.
// A reference may only introduce a custom dependency outside these namespaces.
fn is_custom_dependency(catalog: &HeroCatalog, norm: &str) -> bool {
    let namespace = norm.strip_prefix("materials/").filter(|p| p.starts_with("models/")).unwrap_or(norm);
    is_safe_asset_path(norm)
        && !is_global_path(norm)
        && !norm.starts_with("models/glamour/")
        && !norm.starts_with("sounds/glamour/")
        && !is_dedicated_hero_folder_path(namespace)
        && !catalog.asset_owners.contains_key(norm)
}

fn is_dedicated_hero_folder_path(norm: &str) -> bool {
    norm.starts_with("models/abilities/")
        || norm.starts_with("models/weapons/")
        || norm.starts_with("models/heroes/")
        || norm.starts_with("models/heroes_")
        || norm.starts_with("sounds/abilities/")
        || norm.starts_with("sounds/weapons/")
        || norm.starts_with("sounds/vo/")
        || norm.starts_with("sounds/player/footsteps/")
        || norm.starts_with("sounds/player/movement/")
        || norm.starts_with("soundevents/hero/")
        || norm.starts_with("soundevents/vo/")
        || norm.starts_with("particles/abilities/")
        || norm.starts_with("particles/weapon_fx/")
        || norm.starts_with("materials/particle/abilities/")
}

fn summary_has_dedicated_hero_path(summary: &HeroSliceSummary) -> bool {
    summary
        .model_files
        .iter()
        .chain(&summary.material_files)
        .chain(&summary.texture_files)
        .chain(&summary.sound_files)
        .chain(&summary.particle_files)
        .chain(&summary.other_files)
        .any(|p| is_dedicated_hero_folder_path(p))
}

fn propagate_rerl_owners(
    catalog: &HeroCatalog,
    vpk: &VpkArchive,
    asset_path: &str,
    owners: &BTreeSet<String>,
    per_file_heroes: &mut BTreeMap<String, BTreeSet<String>>,
    depth: usize,
) {
    // A root can lead through both external mesh slots before reaching a
    // material and its texture. Follow the same asset types as the remapper.
    if depth >= SLOT_MESH_COUNT + 2 {
        return;
    }
    let Ok(raw) = vpk.read_entry(asset_path) else {
        return;
    };
    let Ok(vrf) = VrfResource::parse(&raw) else {
        return;
    };
    let Ok(refs) = vrf.rerl_entries() else {
        return;
    };
    for r in refs {
        let mut child_c = normalize_path(&r.path);
        if !child_c.ends_with("_c") {
            child_c.push_str("_c");
        }
        let supported = if asset_path.ends_with(".vmat_c") {
            child_c.ends_with(".vtex_c")
        } else {
            child_c.ends_with(".vmesh_c") || child_c.ends_with(".vmat_c")
        };
        if !supported || !vpk.contains(&child_c) || !is_custom_dependency(catalog, &child_c) {
            continue;
        }
        let entry = per_file_heroes.entry(child_c.clone()).or_default();
        let before = entry.len();
        entry.extend(owners.iter().cloned());
        if entry.len() > before
            && (child_c.ends_with(".vmat_c") || child_c.ends_with(".vmesh_c"))
        {
            propagate_rerl_owners(catalog, vpk, &child_c, owners, per_file_heroes, depth + 1);
        }
    }
}

fn propagate_soundevent_owners(
    catalog: &HeroCatalog,
    vpk: &VpkArchive,
    se_path: &str,
    owners: &BTreeSet<String>,
    per_file_heroes: &mut BTreeMap<String, BTreeSet<String>>,
) {
    let Ok(bytes) = vpk.read_entry(se_path) else {
        return;
    };
    let Ok(vrf) = VrfResource::parse(&bytes) else {
        return;
    };
    let strings: Vec<String> = if let Ok(v5_strings) = vrf.kv3_strings_in(b"DATA") {
        v5_strings
    } else if let Some(data_blk) = vrf.blocks.iter().find(|b| &b.tag == b"DATA")
        && let Ok(doc) = Kv3Document::parse(&data_blk.data)
    {
        let mut out = Vec::new();
        collect_kv3_strings(&doc.root, &mut out);
        out
    } else {
        Vec::new()
    };
    for raw in strings {
        let norm = normalize_path(&raw);
        let dep_c = if norm.ends_with(".vsnd_c") {
            norm
        } else if norm.ends_with(".vsnd") {
            format!("{norm}_c")
        } else {
            continue;
        };
        if !vpk.contains(&dep_c) || !is_custom_dependency(catalog, &dep_c) {
            continue;
        }
        per_file_heroes
            .entry(dep_c)
            .or_default()
            .extend(owners.iter().cloned());
    }
}

fn collect_kv3_strings(node: &glamour_vrf::kv3_ast::Kv3Node, out: &mut Vec<String>) {
    use glamour_vrf::kv3_ast::Kv3Value;
    match &node.value {
        Kv3Value::String(s) => out.push(s.clone()),
        Kv3Value::Array(items) => {
            for item in items {
                collect_kv3_strings(item, out);
            }
        }
        Kv3Value::Object(entries) => {
            for (_, v) in entries {
                collect_kv3_strings(v, out);
            }
        }
        _ => {}
    }
}

fn vpk_archive_sha256(vpk: &VpkArchive) -> Result<String> {
    if vpk.dir_path.as_os_str().is_empty() {
        let mut hasher = Sha256::new();
        hasher.update(b"glamour-vpk-mem-v1\0");
        for (path, entry) in &vpk.entries {
            hasher.update(path.as_bytes());
            hasher.update([0u8]);
            hasher.update(entry.crc32.to_le_bytes());
            hasher.update(entry.archive_index.to_le_bytes());
            hasher.update(entry.entry_offset.to_le_bytes());
            hasher.update(entry.entry_length.to_le_bytes());
            hasher.update((entry.preload.len() as u64).to_le_bytes());
            hasher.update(&entry.preload);
        }
        return Ok(format_digest(hasher.finalize()));
    }

    let ext_chunks: BTreeSet<u16> = vpk
        .entries
        .values()
        .map(|e| e.archive_index)
        .filter(|&idx| idx != VPK_INLINE_ARCHIVE)
        .collect();

    if ext_chunks.is_empty() {
        return file_sha256(&vpk.dir_path);
    }

    let mut hasher = Sha256::new();
    stream_file_into_hasher(&vpk.dir_path, &mut hasher)?;
    for chunk_idx in ext_chunks {
        let chunk_path = glamour_vrf::vpk::resolve_chunk_file_path(&vpk.dir_path, chunk_idx)?;
        if !chunk_path.is_file() {
            return Err(glamour_vrf::Error::InvalidVpk(format!(
                "missing external VPK chunk file '{}'",
                chunk_path.display()
            ))
            .into());
        }
        let chunk_len = std::fs::metadata(&chunk_path)?.len();
        hasher.update(b"\0chunk:");
        hasher.update(chunk_idx.to_le_bytes());
        hasher.update(chunk_len.to_le_bytes());
        stream_file_into_hasher(&chunk_path, &mut hasher)?;
    }
    Ok(format_digest(hasher.finalize()))
}

fn stream_file_into_hasher(path: &Path, hasher: &mut Sha256) -> Result<()> {
    let mut f = File::open(path)?;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(())
}

pub fn file_sha256(path: &Path) -> Result<String> {
    let mut f = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format_digest(hasher.finalize()))
}

pub fn hex_sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format_digest(hasher.finalize())
}

fn format_digest(digest: impl AsRef<[u8]>) -> String {
    let mut s = String::with_capacity(64);
    for b in digest.as_ref() {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}
