//! Wardrobe overview, offline/live settings sync, `.vpk` import validation, cache/quarantine
//! controls, and local Deadlock hero portrait extraction cache.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use flate2::Compression;
use flate2::write::ZlibEncoder;
use serde::{Deserialize, Serialize};
use glamour_agent::config::{
    GlamourSettings, SettingsPatch, UiCommand, default_cache_dir, is_valid_server_url,
};
use glamour_agent::engine::NUM_ROTATING_GENS;
use glamour_agent::library::{LocalHeroMod, LocalModLibrary};
use glamour_safety::validator::SafetyPolicy;
use glamour_vrf::hero_catalog::HeroCatalog;
use glamour_vrf::sound_switch::HeroSoundSlotPlan;
use glamour_vrf::vpk::{VPK_SIGNATURE, VpkArchive};
use glamour_vrf::vrf::VrfResource;

use crate::runtime_status::forward_live_command;
use crate::{Error, Result};

static PORTRAIT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);
const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const MAX_IMPORT_VPK_BYTES: u64 = 2 * 1024 * 1024 * 1024;

fn is_valid_hero_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 64
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Built-in Deadlock hero roster fallback used when `pak01_dir.vpk` is not installed yet.
const FALLBACK_HEROES: &[(&str, &str)] = &[
    ("atlas", "Abrams"),
    ("bebop", "Bebop"),
    ("chrono", "Paradox"),
    ("dynamo", "Dynamo"),
    ("forge", "McGinnis"),
    ("ghost", "Lady Geist"),
    ("gigawatt", "Seven"),
    ("haze", "Haze"),
    ("hornet", "Vindicta"),
    ("inferno", "Infernus"),
    ("kelvin", "Kelvin"),
    ("krill", "Mo & Krill"),
    ("lash", "Lash"),
    ("magician", "Sinclair"),
    ("mirage", "Mirage"),
    ("nano", "Calico"),
    ("orion", "Grey Talon"),
    ("shiv", "Shiv"),
    ("synth", "Pocket"),
    ("tengu", "Ivy"),
    ("viper", "Vyper"),
    ("viscous", "Viscous"),
    ("warden", "Warden"),
    ("wraith", "Wraith"),
    ("wrecker", "Wrecker"),
    ("yamato", "Yamato"),
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModSlotCard {
    pub id: String,
    pub name: String,
    pub slice_sha256: String,
    pub slice_byte_size: u64,
    pub has_visuals: bool,
    pub has_audio: bool,
    pub safety_ok: bool,
    pub skin_safety_ok: bool,
    pub audio_safety_ok: bool,
    pub local_only: bool,
    pub corrupt: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safety_reason: Option<String>,
    pub nsfw: bool,
    pub source_kind: String,
    pub source_file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pack_id: Option<String>,
    pub pack_hero_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeroWardrobeEntry {
    pub slug: String,
    pub display_name: String,
    pub has_mods: bool,
    pub active_skin_id: Option<String>,
    pub active_audio_id: Option<String>,
    pub share_mine: bool,
    pub see_others: bool,
    pub skins: Vec<ModSlotCard>,
    pub audios: Vec<ModSlotCard>,
    pub portrait_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalPackCard {
    pub pack_id: String,
    pub name: String,
    pub hero_count: usize,
    pub visual_hero_count: usize,
    pub audio_hero_count: usize,
    pub active_hero_count: usize,
    pub active_skin_count: usize,
    pub active_audio_count: usize,
    pub has_visuals: bool,
    pub has_audio: bool,
    pub safety_ok: bool,
    pub unsafe_hero_count: usize,
    pub nsfw: bool,
    pub source_kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WardrobeStats {
    pub total_mods: usize,
    pub modded_heroes: usize,
    pub addons_count: usize,
    pub library_count: usize,
    pub cache_bytes: u64,
    pub cache_cap_bytes: u64,
    pub quarantined_count: usize,
    pub trusted_peers_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WardrobeOverview {
    pub heroes: Vec<HeroWardrobeEntry>,
    pub global_packs: Vec<GlobalPackCard>,
    pub settings: GlamourSettings,
    pub stats: WardrobeStats,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportVpkResult {
    pub destination_path: PathBuf,
    pub file_name: String,
    pub byte_size: u64,
    pub renamed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsUpdateResult {
    pub settings: GlamourSettings,
    pub forwarded_live: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotSelectResult {
    pub hero_slug: String,
    pub slot: String,
    pub mod_id: Option<String>,
    pub forwarded_live: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClearCacheResult {
    pub removed_files: usize,
    pub freed_bytes: u64,
}

/// Builds the full Wardrobe view (heroes, skins/audio slots, global packs, settings, stats,
/// and cached local hero portrait paths).
pub fn get_wardrobe_overview(
    citadel_dir: Option<&Path>,
    config_dir: &Path,
) -> Result<WardrobeOverview> {
    get_wardrobe_overview_with_cache(citadel_dir, config_dir, &default_cache_dir())
}

pub fn get_wardrobe_overview_with_cache(
    citadel_dir: Option<&Path>,
    config_dir: &Path,
    cache_dir: &Path,
) -> Result<WardrobeOverview> {
    let settings = GlamourSettings::load_or_default(&config_dir.join("settings.json"));
    let library_dir = config_dir.join("library");

    let mut stock_opt: Option<VpkArchive> = None;
    let mut catalog_opt: Option<HeroCatalog> = None;

    if let Some(citadel) = citadel_dir {
        let pak_path = citadel.join("pak01_dir.vpk");
        if pak_path.is_file()
            && let Ok(vpk) = VpkArchive::open(&pak_path)
            && let Ok(cat) = HeroCatalog::from_stock_vpk(&vpk)
        {
            stock_opt = Some(vpk);
            catalog_opt = Some(cat);
        }
    }

    let mut library = LocalModLibrary::default();
    let mut portraits: BTreeMap<String, PathBuf> = BTreeMap::new();

    if let (Some(stock), Some(catalog)) = (&stock_opt, &catalog_opt) {
        let mut sound_plans = BTreeMap::new();
        for (slug, hero) in &catalog.heroes {
            if let Some(se_path) = &hero.roots.hero_soundevents_c
                && let Ok(plan) =
                    HeroSoundSlotPlan::build_lazy(stock, slug, se_path, NUM_ROTATING_GENS)
            {
                sound_plans.insert(slug.clone(), plan);
            }
        }
        let addons_dir = citadel_dir
            .map(|c| c.join("addons"))
            .unwrap_or_else(|| PathBuf::from("addons"));
        if let Ok((scanned, _stats)) = LocalModLibrary::scan_with_cache(
            stock,
            catalog,
            &sound_plans,
            &addons_dir,
            &library_dir,
            &SafetyPolicy::default(),
            Some(cache_dir),
        ) {
            library = scanned;
        }
        portraits = extract_hero_portraits_with_vpk(stock, catalog, cache_dir);
    }

    let hero_roster: Vec<(String, String)> = if let Some(catalog) = &catalog_opt {
        catalog
            .heroes
            .values()
            .map(|h| (h.slug.clone(), h.display_name.clone()))
            .collect()
    } else {
        FALLBACK_HEROES
            .iter()
            .map(|(slug, name)| ((*slug).to_string(), (*name).to_string()))
            .collect()
    };

    let mut heroes: Vec<HeroWardrobeEntry> = Vec::with_capacity(hero_roster.len());
    let mut total_mods = 0usize;
    let mut modded_heroes = 0usize;

    for (slug, display_name) in hero_roster {
        let mods = library.by_hero.get(&slug);
        let mut skins = Vec::new();
        let mut audios = Vec::new();

        if let Some(list) = mods {
            for m in list {
                let card = mod_to_slot_card(m);
                if m.has_visuals {
                    skins.push(card.clone());
                }
                if m.has_audio {
                    audios.push(card);
                }
            }
            total_mods += list.len();
            if !list.is_empty() {
                modded_heroes += 1;
            }
        }

        let active_skin_id = resolve_offline_selected_skin_id(&settings, &library, &slug);
        let active_audio_id = resolve_offline_selected_audio_id(&settings, &library, &slug);
        let has_mods = !skins.is_empty() || !audios.is_empty();
        let portrait_path = portraits
            .get(&slug)
            .map(|p| p.to_string_lossy().into_owned());

        heroes.push(HeroWardrobeEntry {
            slug: slug.clone(),
            display_name,
            has_mods,
            active_skin_id,
            active_audio_id,
            share_mine: settings.is_hero_shared(&slug),
            see_others: !settings.prefers_local_for(&slug),
            skins,
            audios,
            portrait_path,
        });
    }

    // Sort modded heroes first, then alphabetical by display name.
    heroes.sort_by(|a, b| {
        b.has_mods.cmp(&a.has_mods).then_with(|| {
            a.display_name
                .to_ascii_lowercase()
                .cmp(&b.display_name.to_ascii_lowercase())
        })
    });

    let global_packs: Vec<GlobalPackCard> = library
        .universal_packs
        .iter()
        .map(|pack| {
            let mut active_hero_count = 0usize;
            let mut active_skin_count = 0usize;
            let mut active_audio_count = 0usize;
            for (slug, mod_id) in &pack.hero_mods {
                let skin_on = resolve_offline_selected_skin_id(&settings, &library, slug)
                    .as_deref()
                    == Some(mod_id.as_str());
                let audio_on = resolve_offline_selected_audio_id(&settings, &library, slug)
                    .as_deref()
                    == Some(mod_id.as_str());
                if skin_on {
                    active_skin_count += 1;
                }
                if audio_on {
                    active_audio_count += 1;
                }
                if skin_on || audio_on {
                    active_hero_count += 1;
                }
            }
            GlobalPackCard {
                pack_id: pack.pack_id.clone(),
                name: pack.display_name.clone(),
                hero_count: pack.hero_mods.len(),
                visual_hero_count: pack.visual_hero_count,
                audio_hero_count: pack.audio_hero_count,
                active_hero_count,
                active_skin_count,
                active_audio_count,
                has_visuals: pack.has_visuals,
                has_audio: pack.has_audio,
                safety_ok: pack.safety_ok,
                unsafe_hero_count: pack.unsafe_hero_count,
                nsfw: pack.nsfw,
                source_kind: pack.source_kind.clone(),
            }
        })
        .collect();

    let addons_count = citadel_dir
        .map(|c| count_vpk_files(&c.join("addons"), true))
        .unwrap_or(0);
    let library_count = count_vpk_files(&library_dir, false);
    let cache_bytes = dir_total_bytes(&cache_dir.join("blobs"));
    let cache_cap_bytes = settings.cache_cap_mb.saturating_mul(1024 * 1024);

    let stats = WardrobeStats {
        total_mods,
        modded_heroes,
        addons_count,
        library_count,
        cache_bytes,
        cache_cap_bytes,
        quarantined_count: settings.quarantined_hashes.len(),
        trusted_peers_count: settings.trusted_peers.len(),
    };

    Ok(WardrobeOverview {
        heroes,
        global_packs,
        settings,
        stats,
    })
}

fn mod_to_slot_card(m: &LocalHeroMod) -> ModSlotCard {
    let source_file = m
        .source_vpk_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    ModSlotCard {
        id: m.id.clone(),
        name: m.display_name.clone(),
        slice_sha256: m.slice_sha256.clone(),
        slice_byte_size: m.slice_byte_size,
        has_visuals: m.has_visuals,
        has_audio: m.has_audio,
        safety_ok: m.safety_ok,
        skin_safety_ok: m.skin_safety_ok,
        audio_safety_ok: m.audio_safety_ok,
        local_only: m.is_local_only(),
        corrupt: m.corrupt,
        safety_reason: m.safety_reason.clone(),
        nsfw: m.nsfw,
        source_kind: m.source_kind.clone(),
        source_file,
        pack_id: Some(m.pack_id.clone()),
        pack_hero_count: m.pack_hero_count,
    }
}

fn resolve_offline_selected_skin_id(
    settings: &GlamourSettings,
    library: &LocalModLibrary,
    slug: &str,
) -> Option<String> {
    if let Some(explicit) = settings.local_selected_skin.get(slug) {
        return explicit
            .as_deref()
            .filter(|id| {
                library
                    .find_mod(slug, id)
                    .is_some_and(|m| !m.corrupt && m.has_visuals)
            })
            .map(str::to_string);
    }
    if let Some(legacy) = settings.local_selected_mod.get(slug) {
        return match legacy {
            None => None,
            Some(id) => library
                .find_mod(slug, id)
                .filter(|m| !m.corrupt && m.has_visuals)
                .map(|m| m.id.clone()),
        };
    }
    let list = library.by_hero.get(slug)?;
    list.iter()
        .find(|m| !m.corrupt && m.has_visuals && m.pack_hero_count <= 1)
        .or_else(|| list.iter().find(|m| !m.corrupt && m.has_visuals))
        .map(|m| m.id.clone())
}

fn resolve_offline_selected_audio_id(
    settings: &GlamourSettings,
    library: &LocalModLibrary,
    slug: &str,
) -> Option<String> {
    if let Some(explicit) = settings.local_selected_audio.get(slug) {
        return explicit
            .as_deref()
            .filter(|id| {
                library
                    .find_mod(slug, id)
                    .is_some_and(|m| !m.corrupt && m.has_audio)
            })
            .map(str::to_string);
    }
    if let Some(legacy) = settings.local_selected_mod.get(slug) {
        return match legacy {
            None => None,
            Some(id) => library
                .find_mod(slug, id)
                .filter(|m| !m.corrupt && m.has_audio)
                .map(|m| m.id.clone()),
        };
    }
    let list = library.by_hero.get(slug)?;
    list.iter()
        .find(|m| !m.corrupt && m.has_audio && m.pack_hero_count <= 1)
        .or_else(|| list.iter().find(|m| !m.corrupt && m.has_audio))
        .map(|m| m.id.clone())
}

/// Validates a `.vpk` file (extension + `0x55AA1234` magic + readable header) and copies it
/// safely into `<config_dir>/library/` without overwriting existing files.
pub fn import_vpk_to_library(config_dir: &Path, source_path: &Path) -> Result<ImportVpkResult> {
    if !source_path.is_file() {
        return Err(Error::InvalidInput(format!(
            "VPK file does not exist: {}",
            source_path.display()
        )));
    }
    let meta = std::fs::metadata(source_path)?;
    if meta.len() > MAX_IMPORT_VPK_BYTES {
        return Err(Error::InvalidInput(format!(
            "VPK file exceeds maximum import size of {} MiB.",
            MAX_IMPORT_VPK_BYTES / (1024 * 1024)
        )));
    }
    let has_vpk_ext = source_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("vpk"));
    if !has_vpk_ext {
        return Err(Error::InvalidInput(
            "Only .vpk files can be imported into the Glamour library.".into(),
        ));
    }

    // Validate VPK magic header (`0x55aa1234`) and readable directory tree.
    {
        let mut f = File::open(source_path)?;
        let mut hdr = [0u8; 12];
        f.read_exact(&mut hdr).map_err(|_| {
            Error::InvalidInput("File is too short to be a valid Source 2 .vpk archive.".into())
        })?;
        let magic = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
        if magic != VPK_SIGNATURE {
            return Err(Error::InvalidInput(format!(
                "Invalid VPK signature 0x{magic:08x} (expected 0x{VPK_SIGNATURE:08x})."
            )));
        }
        let version = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
        if version != 1 && version != 2 {
            return Err(Error::InvalidInput(format!(
                "Unsupported VPK version {version} (expected 1 or 2)."
            )));
        }
    }
    // Verify directory tree parses cleanly before copying, and detect any external VPK chunks.
    let archive = VpkArchive::open(source_path).map_err(|e| {
        Error::InvalidInput(format!("VPK archive failed validation: {e}"))
    })?;

    let mut ext_chunks: std::collections::BTreeSet<u16> = std::collections::BTreeSet::new();
    for entry in archive.entries.values() {
        if entry.archive_index != glamour_vrf::vpk::VPK_INLINE_ARCHIVE {
            ext_chunks.insert(entry.archive_index);
        }
    }

    let mut chunk_sources: Vec<(u16, PathBuf, u64)> = Vec::with_capacity(ext_chunks.len());
    let mut total_import_bytes: u64 = meta.len();
    for chunk_idx in &ext_chunks {
        let chunk_src = glamour_vrf::vpk::resolve_chunk_file_path(source_path, *chunk_idx)
            .map_err(|e| {
                Error::InvalidInput(format!(
                    "Multi-chunk VPK cannot be imported: {e}"
                ))
            })?;
        if !chunk_src.is_file() {
            return Err(Error::InvalidInput(format!(
                "Multi-chunk VPK is missing sibling chunk file '{}'. Place all *_NNN.vpk files next to the *_dir.vpk before importing.",
                chunk_src.file_name().and_then(|n| n.to_str()).unwrap_or("chunk.vpk")
            )));
        }
        let chunk_len = std::fs::metadata(&chunk_src)?.len();
        total_import_bytes = total_import_bytes.saturating_add(chunk_len);
        if total_import_bytes > MAX_IMPORT_VPK_BYTES {
            return Err(Error::InvalidInput(format!(
                "Multi-chunk VPK total size exceeds maximum import size of {} MiB.",
                MAX_IMPORT_VPK_BYTES / (1024 * 1024)
            )));
        }
        chunk_sources.push((*chunk_idx, chunk_src, chunk_len));
    }

    let raw_stem = source_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("mod");
    let clean_stem = sanitize_vpk_stem(raw_stem);

    let library_dir = config_dir.join("library");
    std::fs::create_dir_all(&library_dir)?;

    let is_split_dir_vpk = !chunk_sources.is_empty();
    let split_base = if is_split_dir_vpk {
        let lower = clean_stem.to_ascii_lowercase();
        if lower.ends_with("_dir") && clean_stem.len() > 4 {
            clean_stem[..clean_stem.len() - 4].to_string()
        } else {
            clean_stem.clone()
        }
    } else {
        clean_stem.clone()
    };

    let make_candidate_names = |counter: Option<u32>| -> (String, Vec<(u16, String)>) {
        if is_split_dir_vpk {
            let prefix = match counter {
                Some(n) => format!("{split_base}_{n}"),
                None => split_base.clone(),
            };
            let dir_name = format!("{prefix}_dir.vpk");
            let chunks = chunk_sources
                .iter()
                .map(|(idx, _, _)| (*idx, format!("{prefix}_{idx:03}.vpk")))
                .collect();
            (dir_name, chunks)
        } else {
            let name = match counter {
                Some(n) => format!("{clean_stem}_{n}.vpk"),
                None => format!("{clean_stem}.vpk"),
            };
            (name, Vec::new())
        }
    };

    let (mut dest_name, mut dest_chunk_names) = make_candidate_names(None);
    let mut renamed = false;
    let mut counter = 2u32;
    while library_dir.join(&dest_name).exists()
        || dest_chunk_names
            .iter()
            .any(|(_, cname)| library_dir.join(cname).exists())
    {
        renamed = true;
        let next = make_candidate_names(Some(counter));
        dest_name = next.0;
        dest_chunk_names = next.1;
        counter += 1;
    }
    let dest_path = library_dir.join(&dest_name);

    // Copy sibling chunks first (atomically via temp files), then the directory VPK last,
    // rolling back every created file if any copy/rename fails.
    let mut committed_files: Vec<PathBuf> = Vec::with_capacity(dest_chunk_names.len() + 1);
    let mut total_copied: u64 = 0;

    let copy_atomic = |src: &Path, dst: &Path, name: &str| -> std::io::Result<u64> {
        let seq = PORTRAIT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = library_dir.join(format!(".{name}.glamour-tmp.{}.{seq}", std::process::id()));
        let res = std::fs::copy(src, &tmp_path).and_then(|bytes| {
            if let Ok(f) = File::open(&tmp_path) {
                let _ = f.sync_all();
            }
            std::fs::rename(&tmp_path, dst)?;
            Ok(bytes)
        });
        if res.is_err() {
            let _ = std::fs::remove_file(&tmp_path);
        }
        res
    };

    for ((_, chunk_src, _), (_, chunk_dest_name)) in
        chunk_sources.iter().zip(dest_chunk_names.iter())
    {
        let chunk_dst = library_dir.join(chunk_dest_name);
        match copy_atomic(chunk_src, &chunk_dst, chunk_dest_name) {
            Ok(bytes) => {
                total_copied = total_copied.saturating_add(bytes);
                committed_files.push(chunk_dst);
            }
            Err(e) => {
                for created in &committed_files {
                    let _ = std::fs::remove_file(created);
                }
                return Err(e.into());
            }
        }
    }

    match copy_atomic(source_path, &dest_path, &dest_name) {
        Ok(bytes) => Ok(ImportVpkResult {
            destination_path: dest_path,
            file_name: dest_name,
            byte_size: total_copied.saturating_add(bytes),
            renamed,
        }),
        Err(e) => {
            for created in &committed_files {
                let _ = std::fs::remove_file(created);
            }
            Err(e.into())
        }
    }
}

fn sanitize_vpk_stem(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_underscore = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '.' {
            out.push(ch);
            prev_underscore = false;
        } else if (ch == '_' || ch == ' ') && !out.is_empty() && !prev_underscore {
            out.push('_');
            prev_underscore = true;
        }
    }
    let trimmed = out.trim_matches(|c| c == '.' || c == '_' || c == '-');
    if trimmed.is_empty() {
        return "imported_mod".to_string();
    }
    let truncated: String = trimmed.chars().take(96).collect();
    let base_token = truncated
        .split('.')
        .next()
        .unwrap_or(&truncated)
        .to_ascii_uppercase();
    let is_windows_reserved = matches!(
        base_token.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if is_windows_reserved {
        format!("mod_{truncated}")
    } else {
        truncated
    }
}

/// Atomically applies `patch` to `<config_dir>/settings.json` and forwards `UpdateSettings` to a
/// running `glamour-agent` bridge if active.
pub async fn update_settings_and_sync(
    config_dir: &Path,
    patch: SettingsPatch,
) -> Result<SettingsUpdateResult> {
    let settings = apply_settings_patch_offline(config_dir, &patch)?;
    let cmd = serde_json::to_value(UiCommand::UpdateSettings { patch })?;
    let forwarded_live = forward_live_command(&cmd).await.unwrap_or(false);
    Ok(SettingsUpdateResult {
        settings,
        forwarded_live,
    })
}

/// Applies `patch` synchronously to `<config_dir>/settings.json`.
pub fn apply_settings_patch_offline(
    config_dir: &Path,
    patch: &SettingsPatch,
) -> Result<GlamourSettings> {
    let settings_path = config_dir.join("settings.json");
    let mut settings = GlamourSettings::load_or_default(&settings_path);
    if let Some(v) = patch.enabled {
        settings.enabled = v;
    }
    if let Some(v) = patch.hide_nsfw {
        settings.hide_nsfw = v;
    }
    if let Some(v) = patch.streamer_sfw_only {
        settings.streamer_sfw_only = v;
    }
    settings.apply_stranger_trust_patch(patch);
    if let Some(v) = patch.vanilla_when_peer_unmodded {
        settings.vanilla_when_peer_unmodded = v;
    }
    if let Some(v) = patch.max_download_wait_ms {
        settings.max_download_wait_ms = v;
    }
    if let Some(v) = patch.cache_cap_mb {
        settings.cache_cap_mb = v;
    }
    if let Some(ref map) = patch.per_hero_share {
        for (k, &v) in map {
            settings.per_hero_share.insert(k.to_ascii_lowercase(), v);
        }
    }
    if let Some(ref map) = patch.per_hero_prefer_local {
        for (k, &v) in map {
            settings
                .per_hero_prefer_local
                .insert(k.to_ascii_lowercase(), v);
        }
    }
    if let Some(ref raw_url) = patch.server_url {
        let trimmed = raw_url.trim().trim_end_matches('/').to_string();
        if is_valid_server_url(&trimmed) {
            settings.server_url = trimmed;
        }
    }
    settings.sanitize_in_place();
    settings.save(&settings_path)?;
    Ok(settings)
}

/// Selects a skin, audio, or combined mod slot for `hero_slug` (`mod_id = None` sets vanilla),
/// persisting to `settings.json` and forwarding live to `glamour-agent` if running.
pub async fn select_hero_slot(
    config_dir: &Path,
    hero_slug: &str,
    slot: &str,
    mod_id: Option<String>,
) -> Result<SlotSelectResult> {
    let slug = hero_slug.trim().to_ascii_lowercase();
    if !is_valid_hero_slug(&slug) {
        return Err(Error::InvalidInput("invalid hero_slug".into()));
    }
    let norm_slot = match slot.trim().to_ascii_lowercase().as_str() {
        "skin" => "skin",
        "audio" => "audio",
        "both" | "" => "both",
        other => {
            return Err(Error::InvalidInput(format!(
                "invalid slot '{other}' (expected 'skin', 'audio', or 'both')"
            )));
        }
    };

    let settings_path = config_dir.join("settings.json");
    let mut settings = GlamourSettings::load_or_default(&settings_path);
    match norm_slot {
        "skin" => {
            settings
                .local_selected_skin
                .insert(slug.clone(), mod_id.clone());
        }
        "audio" => {
            settings
                .local_selected_audio
                .insert(slug.clone(), mod_id.clone());
        }
        _ => {
            settings
                .local_selected_skin
                .insert(slug.clone(), mod_id.clone());
            settings
                .local_selected_audio
                .insert(slug.clone(), mod_id.clone());
            settings
                .local_selected_mod
                .insert(slug.clone(), mod_id.clone());
        }
    }
    settings.save(&settings_path)?;

    let cmd = serde_json::to_value(UiCommand::SelectLocalMod {
        hero_slug: slug.clone(),
        mod_id: mod_id.clone(),
        slot: Some(norm_slot.to_string()),
    })?;
    let forwarded_live = forward_live_command(&cmd).await.unwrap_or(false);

    Ok(SlotSelectResult {
        hero_slug: slug,
        slot: norm_slot.to_string(),
        mod_id,
        forwarded_live,
    })
}

/// Toggles a multi-hero universal pack (`pack_id`) on or off both in `settings.json` (when
/// `citadel_dir` is available for offline resolution) and live in a running `glamour-agent`.
pub async fn select_global_pack(
    config_dir: &Path,
    citadel_dir: Option<&Path>,
    pack_id: &str,
    enabled: bool,
    slot: Option<&str>,
    override_custom: bool,
) -> Result<bool> {
    let norm_slot = match slot.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("both") => "both",
        Some("skin") => "skin",
        Some("audio") => "audio",
        Some(other) => {
            return Err(Error::InvalidInput(format!(
                "invalid slot '{other}' (expected 'skin', 'audio', or 'both')"
            )));
        }
    };

    if let Some(citadel) = citadel_dir {
        let pak_path = citadel.join("pak01_dir.vpk");
        if pak_path.is_file()
            && let Ok(stock) = VpkArchive::open(&pak_path)
            && let Ok(catalog) = HeroCatalog::from_stock_vpk(&stock)
        {
            let mut sound_plans = BTreeMap::new();
            for (slug, hero) in &catalog.heroes {
                if let Some(se_path) = &hero.roots.hero_soundevents_c
                    && let Ok(plan) =
                        HeroSoundSlotPlan::build_lazy(&stock, slug, se_path, NUM_ROTATING_GENS)
                {
                    sound_plans.insert(slug.clone(), plan);
                }
            }
            if let Ok((library, _)) = LocalModLibrary::scan_with_cache(
                &stock,
                &catalog,
                &sound_plans,
                &citadel.join("addons"),
                &config_dir.join("library"),
                &SafetyPolicy::default(),
                Some(&default_cache_dir()),
            ) && let Some(pack) = library.find_universal_pack(pack_id)
            {
                let settings_path = config_dir.join("settings.json");
                let mut settings = GlamourSettings::load_or_default(&settings_path);
                let is_broad_pack = pack.hero_mods.len() >= 10;
                let want_skin = norm_slot != "audio" && pack.has_visuals;
                let want_audio = norm_slot != "skin" && pack.has_audio;
                for (slug, mod_id) in &pack.hero_mods {
                    let Some(m) = library.find_mod(slug, mod_id) else {
                        continue;
                    };
                    if m.corrupt {
                        continue;
                    }
                    if want_skin && m.has_visuals {
                        let cur = resolve_offline_selected_skin_id(&settings, &library, slug);
                        if enabled {
                            let preserve = is_broad_pack
                                && !override_custom
                                && cur.as_deref().is_some_and(|cid| {
                                    cid != mod_id.as_str()
                                        && library
                                            .find_mod(slug, cid)
                                            .is_some_and(|cm| cm.pack_hero_count <= 1)
                                });
                            if !preserve {
                                settings
                                    .local_selected_skin
                                    .insert(slug.clone(), Some(mod_id.clone()));
                            }
                        } else if cur.as_deref() == Some(mod_id.as_str()) {
                            settings.local_selected_skin.insert(slug.clone(), None);
                        }
                    }
                    if want_audio && m.has_audio {
                        let cur = resolve_offline_selected_audio_id(&settings, &library, slug);
                        if enabled {
                            let preserve = is_broad_pack
                                && !override_custom
                                && cur.as_deref().is_some_and(|cid| {
                                    cid != mod_id.as_str()
                                        && library
                                            .find_mod(slug, cid)
                                            .is_some_and(|cm| cm.pack_hero_count <= 1)
                                });
                            if !preserve {
                                settings
                                    .local_selected_audio
                                    .insert(slug.clone(), Some(mod_id.clone()));
                            }
                        } else if cur.as_deref() == Some(mod_id.as_str()) {
                            settings.local_selected_audio.insert(slug.clone(), None);
                        }
                    }
                }
                settings.save(&settings_path)?;
            }
        }
    }

    let cmd = serde_json::to_value(UiCommand::SelectGlobalPack {
        pack_id: pack_id.to_string(),
        enabled,
        slot: Some(norm_slot.to_string()),
        override_custom,
    })?;
    Ok(forward_live_command(&cmd).await.unwrap_or(false))
}

/// Updates per-hero `share_mine` (`per_hero_share`) and/or `see_others` (`!per_hero_prefer_local`)
/// settings and forwards live to `glamour-agent` if running.
pub async fn set_hero_sharing(
    config_dir: &Path,
    hero_slug: &str,
    share_mine: Option<bool>,
    see_others: Option<bool>,
) -> Result<SettingsUpdateResult> {
    let slug = hero_slug.trim().to_ascii_lowercase();
    if !is_valid_hero_slug(&slug) {
        return Err(Error::InvalidInput("invalid hero_slug".into()));
    }
    let mut patch = SettingsPatch::default();
    if let Some(share) = share_mine {
        let mut map = BTreeMap::new();
        map.insert(slug.clone(), share);
        patch.per_hero_share = Some(map);
    }
    if let Some(see) = see_others {
        let mut map = BTreeMap::new();
        map.insert(slug, !see);
        patch.per_hero_prefer_local = Some(map);
    }
    update_settings_and_sync(config_dir, patch).await
}

/// Persists per-peer Hide / Mute / Trust overrides into `settings.json` and forwards
/// `SetPeerOverride` live to `glamour-agent` if running.
pub async fn set_peer_override(
    config_dir: &Path,
    peer_id: &str,
    hidden: Option<bool>,
    muted: Option<bool>,
    trusted: Option<bool>,
) -> Result<SettingsUpdateResult> {
    let trimmed = peer_id.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(Error::InvalidInput("peer_id must be 1..=128 characters".into()));
    }
    let normalized = trimmed.to_ascii_lowercase();
    let settings_path = config_dir.join("settings.json");
    let mut settings = GlamourSettings::load_or_default(&settings_path);
    if let Some(h) = hidden {
        settings
            .hidden_peers
            .retain(|p| !p.eq_ignore_ascii_case(&normalized));
        if h {
            settings.hidden_peers.insert(normalized.clone());
        }
    }
    if let Some(m) = muted {
        settings
            .muted_peers
            .retain(|p| !p.eq_ignore_ascii_case(&normalized));
        if m {
            settings.muted_peers.insert(normalized.clone());
        }
    }
    if let Some(t) = trusted {
        settings
            .trusted_peers
            .retain(|p| !p.eq_ignore_ascii_case(&normalized));
        if t {
            settings.trusted_peers.insert(normalized.clone());
        } else {
            settings.trusted_peer_names.remove(&normalized);
            settings.trusted_peer_names.remove(trimmed);
        }
    }
    settings.sanitize_in_place();
    settings.save(&settings_path)?;

    let cmd = serde_json::to_value(UiCommand::SetPeerOverride {
        peer_id: normalized,
        hidden,
        muted,
        trusted,
    })?;
    let forwarded_live = forward_live_command(&cmd).await.unwrap_or(false);
    Ok(SettingsUpdateResult {
        settings,
        forwarded_live,
    })
}

/// Clears downloaded peer `.vpk` blobs in `<cache_dir>/blobs/` and orphaned derived slice
/// pointers in `<cache_dir>/derived/` while preserving hero portraits and local scan cache.
pub fn clear_peer_cache(cache_dir_override: Option<&Path>) -> Result<ClearCacheResult> {
    let cache_dir = cache_dir_override
        .map(Path::to_path_buf)
        .unwrap_or_else(default_cache_dir);
    let blobs_dir = cache_dir.join("blobs");
    let derived_dir = cache_dir.join("derived");
    let mut removed_files = 0usize;
    let mut freed_bytes = 0u64;
    if blobs_dir.is_dir() {
        for entry in std::fs::read_dir(&blobs_dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type().is_ok_and(|ft| ft.is_file()) {
                let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
                if std::fs::remove_file(&path).is_ok() {
                    removed_files += 1;
                    freed_bytes = freed_bytes.saturating_add(len);
                }
            }
        }
    }
    if derived_dir.is_dir() {
        for entry in std::fs::read_dir(&derived_dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type().is_ok_and(|ft| ft.is_file()) {
                let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
                if std::fs::remove_file(&path).is_ok() {
                    removed_files += 1;
                    freed_bytes = freed_bytes.saturating_add(len);
                }
            }
        }
    }
    Ok(ClearCacheResult {
        removed_files,
        freed_bytes,
    })
}

/// Removes a single SHA-256 hash from `settings.quarantined_hashes`.
pub fn unquarantine_hash(config_dir: &Path, hash: &str) -> Result<bool> {
    let norm = hash.trim().to_ascii_lowercase();
    let settings_path = config_dir.join("settings.json");
    let mut settings = GlamourSettings::load_or_default(&settings_path);
    let before = settings.quarantined_hashes.len();
    settings
        .quarantined_hashes
        .retain(|h| !h.eq_ignore_ascii_case(&norm));
    let removed = settings.quarantined_hashes.len() < before;
    if removed {
        settings.save(&settings_path)?;
    }
    Ok(removed)
}

/// Clears all auto-quarantined peer hashes from `settings.json`, returning how many were cleared.
pub fn clear_all_quarantined(config_dir: &Path) -> Result<usize> {
    let settings_path = config_dir.join("settings.json");
    let mut settings = GlamourSettings::load_or_default(&settings_path);
    let count = settings.quarantined_hashes.len();
    if count > 0 {
        settings.quarantined_hashes.clear();
        settings.save(&settings_path)?;
    }
    Ok(count)
}

/// Validates a 64-character hex Friend Code (`peer_id`), adds it to `settings.trusted_peers`
/// with an optional sanitized nickname (`<= 32` chars) in `settings.trusted_peer_names`, persists
/// `settings.json`, and forwards `SetPeerOverride { trusted: Some(true) }` if the agent is live.
pub async fn add_trusted_peer(
    config_dir: &Path,
    peer_id: &str,
    nickname: Option<&str>,
) -> Result<SettingsUpdateResult> {
    let normalized = peer_id.trim().to_ascii_lowercase();
    if normalized.len() != 64
        || !normalized
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(Error::InvalidInput(
            "Invalid friend code: expected a 64-character hexadecimal Device ID.".into(),
        ));
    }

    let sanitized_nickname: Option<String> = nickname.and_then(|raw| {
        let cleaned: String = raw
            .chars()
            .filter(|c| !c.is_control())
            .collect::<String>()
            .trim()
            .chars()
            .take(32)
            .collect();
        if cleaned.is_empty() {
            None
        } else {
            Some(cleaned)
        }
    });

    let settings_path = config_dir.join("settings.json");
    let mut settings = GlamourSettings::load_or_default(&settings_path);
    settings
        .trusted_peers
        .retain(|existing| !existing.eq_ignore_ascii_case(&normalized));
    settings.trusted_peers.insert(normalized.clone());
    if let Some(name) = sanitized_nickname {
        settings.trusted_peer_names.insert(normalized.clone(), name);
    }
    settings.sanitize_in_place();
    settings.save(&settings_path)?;

    let cmd = serde_json::to_value(UiCommand::SetPeerOverride {
        peer_id: normalized,
        hidden: None,
        muted: None,
        trusted: Some(true),
    })?;
    let forwarded_live = forward_live_command(&cmd).await.unwrap_or(false);
    Ok(SettingsUpdateResult {
        settings,
        forwarded_live,
    })
}

/// Removes a trusted friend peer from `settings.trusted_peers` and `settings.trusted_peer_names`,
/// and forwards the override if live.
pub async fn remove_trusted_peer(config_dir: &Path, peer_id: &str) -> Result<bool> {
    let trimmed = peer_id.trim();
    let lowered = trimmed.to_ascii_lowercase();
    let settings_path = config_dir.join("settings.json");
    let mut settings = GlamourSettings::load_or_default(&settings_path);
    let before = settings.trusted_peers.len();
    settings
        .trusted_peers
        .retain(|existing| !existing.eq_ignore_ascii_case(trimmed));
    let removed_peer = settings.trusted_peers.len() < before;
    let removed_name = settings.trusted_peer_names.remove(&lowered).is_some()
        || settings.trusted_peer_names.remove(trimmed).is_some();
    let removed = removed_peer || removed_name;
    if removed {
        settings.sanitize_in_place();
        settings.save(&settings_path)?;
        let cmd = serde_json::to_value(UiCommand::SetPeerOverride {
            peer_id: trimmed.to_string(),
            hidden: None,
            muted: None,
            trusted: Some(false),
        })?;
        let _ = forward_live_command(&cmd).await;
    }
    Ok(removed)
}

// ============================================================================
// Local Hero Portrait Extraction Cache (`.vtex_c` -> `<cache_dir>/portraits/<slug>.png`)
// ============================================================================

/// Extracts and disk-caches Deadlock hero card portraits from the local `pak01_dir.vpk` into
/// `<cache_dir>/portraits/<slug>.png`. Never errors if Deadlock is absent or a texture uses
/// an unsupported format — cleanly omits that hero so the UI renders its Art Deco monogram.
pub fn extract_hero_portraits(citadel_dir: &Path, cache_dir: &Path) -> BTreeMap<String, PathBuf> {
    let pak_path = citadel_dir.join("pak01_dir.vpk");
    let Ok(stock) = VpkArchive::open(&pak_path) else {
        return BTreeMap::new();
    };
    let Ok(catalog) = HeroCatalog::from_stock_vpk(&stock) else {
        return BTreeMap::new();
    };
    extract_hero_portraits_with_vpk(&stock, &catalog, cache_dir)
}

pub(crate) fn extract_hero_portraits_with_vpk(
    stock: &VpkArchive,
    catalog: &HeroCatalog,
    cache_dir: &Path,
) -> BTreeMap<String, PathBuf> {
    let mut out = BTreeMap::new();
    let portraits_dir = cache_dir.join("portraits");
    if std::fs::create_dir_all(&portraits_dir).is_err() {
        return out;
    }

    for (slug, hero) in &catalog.heroes {
        if !is_valid_hero_slug(slug) {
            continue;
        }
        let dest = portraits_dir.join(format!("{slug}.png"));
        if is_valid_cached_png(&dest) {
            out.insert(slug.clone(), dest);
            continue;
        }

        let mut candidates: Vec<String> = Vec::with_capacity(3);
        if let Some(ref s2r) = hero.portrait_image {
            let stripped = s2r.strip_prefix("s2r://").unwrap_or(s2r);
            let compiled = if stripped.ends_with("_c") {
                stripped.to_string()
            } else {
                format!("{stripped}_c")
            };
            candidates.push(compiled);
        }
        candidates.push(format!("panorama/images/heroes/{slug}_card_psd.vtex_c"));
        candidates.push(format!("panorama/images/heroes/{slug}_sm_psd.vtex_c"));

        for vpk_path in candidates {
            let Ok(raw) = stock.read_entry(&vpk_path) else {
                continue;
            };
            if let Some(png_bytes) = decode_vtex_c_to_png(&raw)
                && write_portrait_atomic(&dest, &png_bytes).is_ok()
            {
                out.insert(slug.clone(), dest);
                break;
            }
        }
    }

    out
}

fn is_valid_cached_png(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut sig = [0u8; 8];
    f.read_exact(&mut sig).is_ok() && &sig == PNG_SIGNATURE
}

fn write_portrait_atomic(dest: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let fname = dest
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("portrait.png");
    let seq = PORTRAIT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{fname}.tmp.{}.{seq}", std::process::id()));
    let res = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return res;
    }
    if let Err(e) = std::fs::rename(&tmp, dest) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Decodes a Source 2 `.vtex_c` payload into PNG bytes.
///
/// Supports:
/// 1. Embedded PNG textures (e.g., `PNG_RGBA8888` / `PNG_DXT5` — extracts the largest/last mip PNG).
/// 2. Uncompressed `BGRA8888` (format `28`, used by Deadlock hero cards) and `RGBA8888` (format `4`).
pub fn decode_vtex_c_to_png(raw: &[u8]) -> Option<Vec<u8>> {
    let vrf = VrfResource::parse(raw).ok()?;

    // 1. Check for embedded PNG in streaming trailing_data (Source 2 stores mips smallest -> largest,
    // so the last PNG signature in trailing_data is mip 0).
    if let Some(png) = extract_last_embedded_png(&vrf.trailing_data) {
        return Some(png);
    }

    // 2. Parse Source 2 VTEX `DATA` header for uncompressed RGBA8888 (4) or BGRA8888 (28).
    let data_blk = vrf.blocks.iter().find(|b| &b.tag == b"DATA")?;
    if data_blk.data.len() < 28 {
        return None;
    }
    let width = u16::from_le_bytes(data_blk.data[20..22].try_into().ok()?) as usize;
    let height = u16::from_le_bytes(data_blk.data[22..24].try_into().ok()?) as usize;
    let depth = u16::from_le_bytes(data_blk.data[24..26].try_into().ok()?);
    let format = data_blk.data[26];
    if width == 0 || height == 0 || width > 4096 || height > 4096 || depth == 0 {
        return None;
    }
    if format != 4 && format != 28 {
        return None;
    }

    let mip0_len = width.checked_mul(height)?.checked_mul(4)?;
    if vrf.trailing_data.len() < mip0_len {
        return None;
    }
    let mip0 = &vrf.trailing_data[vrf.trailing_data.len() - mip0_len..];

    let rgba: Vec<u8> = if format == 28 {
        // BGRA8888 -> RGBA8888
        let mut buf = Vec::with_capacity(mip0_len);
        for &[b, g, r, a] in mip0.as_chunks::<4>().0 {
            buf.extend_from_slice(&[r, g, b, a]);
        }
        buf
    } else {
        mip0.to_vec()
    };

    encode_rgba_png(width as u32, height as u32, &rgba)
}

fn extract_last_embedded_png(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < PNG_SIGNATURE.len() + 12 {
        return None;
    }
    let mut last_pos = None;
    for i in 0..=(data.len() - PNG_SIGNATURE.len()) {
        if &data[i..i + PNG_SIGNATURE.len()] == PNG_SIGNATURE {
            last_pos = Some(i);
        }
    }
    let start = last_pos?;
    let slice = &data[start..];
    // Walk PNG chunks cleanly to locate the end of `IEND`.
    let mut pos = PNG_SIGNATURE.len();
    while pos + 12 <= slice.len() {
        let chunk_len = u32::from_be_bytes(slice[pos..pos + 4].try_into().ok()?) as usize;
        let chunk_type = &slice[pos + 4..pos + 8];
        let next_pos = pos.checked_add(12)?.checked_add(chunk_len)?;
        if next_pos > slice.len() {
            return None;
        }
        pos = next_pos;
        if chunk_type == b"IEND" {
            return Some(slice[..pos].to_vec());
        }
    }
    None
}

/// Minimal standards-compliant 8-bit RGBA PNG encoder using `flate2` + `crc32fast`.
pub(crate) fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let row_bytes = (width as usize).checked_mul(4)?;
    let expected = row_bytes.checked_mul(height as usize)?;
    if rgba.len() != expected {
        return None;
    }

    let mut raw_scanlines = Vec::with_capacity((row_bytes + 1).checked_mul(height as usize)?);
    for row in rgba.chunks_exact(row_bytes) {
        raw_scanlines.push(0u8); // Filter type 0 (None)
        raw_scanlines.extend_from_slice(row);
    }

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(&raw_scanlines).ok()?;
    let compressed = encoder.finish().ok()?;

    let mut out = Vec::with_capacity(64 + compressed.len());
    out.extend_from_slice(PNG_SIGNATURE);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // color type: RGBA
    ihdr[10] = 0; // compression
    ihdr[11] = 0; // filter
    ihdr[12] = 0; // interlace
    write_png_chunk(&mut out, b"IHDR", &ihdr);
    write_png_chunk(&mut out, b"IDAT", &compressed);
    write_png_chunk(&mut out, b"IEND", &[]);
    Some(out)
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(chunk_type);
    hasher.update(data);
    out.extend_from_slice(&hasher.finalize().to_be_bytes());
}

fn is_split_vpk_chunk_with_dir(path: &Path, file_name_lower: &str) -> bool {
    let Some(stem) = file_name_lower.strip_suffix(".vpk") else {
        return false;
    };
    let Some((prefix, suffix)) = stem.rsplit_once('_') else {
        return false;
    };
    if prefix.is_empty() || suffix.len() != 3 || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Some(parent) = path.parent() else {
        return false;
    };
    let raw_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(file_name_lower);
    let raw_prefix = &raw_name[..prefix.len()];
    parent.join(format!("{raw_prefix}_dir.vpk")).is_file()
        || parent.join(format!("{prefix}_dir.vpk")).is_file()
}

fn count_vpk_files(dir: &Path, addons_only: bool) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    rd.filter_map(|e| e.ok())
        .filter(|e| e.path().is_file())
        .filter(|e| {
            e.file_name().to_str().is_some_and(|n| {
                let low = n.to_ascii_lowercase();
                if addons_only {
                    low.starts_with("pak") && low.ends_with("_dir.vpk")
                } else {
                    low.ends_with(".vpk") && !is_split_vpk_chunk_with_dir(&e.path(), &low)
                }
            })
        })
        .count()
}

fn dir_total_bytes(dir: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            total = total.saturating_add(dir_total_bytes(&entry.path()));
        } else if ft.is_file() {
            total = total.saturating_add(entry.metadata().map(|m| m.len()).unwrap_or(0));
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::{is_valid_hero_slug, sanitize_vpk_stem};

    #[test]
    fn sanitize_vpk_stem_guards_windows_reserved_device_names() {
        assert_eq!(sanitize_vpk_stem("CON"), "mod_CON");
        assert_eq!(sanitize_vpk_stem("nul"), "mod_nul");
        assert_eq!(sanitize_vpk_stem("COM1"), "mod_COM1");
        assert_eq!(sanitize_vpk_stem("lpt9"), "mod_lpt9");
        assert_eq!(sanitize_vpk_stem("PRN.backup"), "mod_PRN.backup");
        assert_eq!(sanitize_vpk_stem("normal_skin"), "normal_skin");
        assert_eq!(sanitize_vpk_stem("   ...   "), "imported_mod");
    }

    #[test]
    fn hero_slug_validation_rejects_traversal_and_invalid_chars() {
        assert!(is_valid_hero_slug("atlas"));
        assert!(is_valid_hero_slug("hero_99"));
        assert!(!is_valid_hero_slug(""));
        assert!(!is_valid_hero_slug("../atlas"));
        assert!(!is_valid_hero_slug("atlas/evil"));
        assert!(!is_valid_hero_slug("Atlas"));
        assert!(!is_valid_hero_slug(&"a".repeat(65)));
    }
}
