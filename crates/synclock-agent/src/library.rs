//! Zero-config local mod scanner (`addons/` + `synclock/library/`) and standalone hero slice exporter.
//!
//! Scans both:
//! 1. `<Deadlock>/game/citadel/addons/pak*_dir.vpk` (Deadlock Mod Manager / execs / manual installs)
//! 2. `<config_dir>/library/*.vpk` (optional extra skins/SFX for the solo live no-restart switcher)
//!
//! Automatically extracts per-hero slices, runs `synclock-safety` independently for Skin vs Audio,
//! resolves friendly mod titles (embedded metadata -> mod manager manifests -> fresh `mods.txt` -> smart fallback),
//! and builds standalone deterministic `.vpk` hero slices ready for SHA-256 deduplicated R2 upload.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use synclock_safety::classifier::{HeroSliceSummary, classify_vpk, hex_sha256};
use synclock_safety::validator::{
    SafetyPolicy, ViolationKind, sanitize_display_text, validate_hero_files,
};
use synclock_vrf::hero_catalog::HeroCatalog;
use synclock_vrf::remap::{HeroRootPaths, remap_hero_mod};
use synclock_vrf::sound_switch::HeroSoundSlotPlan;
use synclock_vrf::vpk::{VPK_INLINE_ARCHIVE, VpkArchive, VpkDirSpec, build_vpk_v2_dir, crc32};

use crate::config::UiInstalledMod;
use crate::{Error, Result};

#[derive(Debug, Clone)]
pub struct LocalHeroMod {
    pub id: String,
    pub display_name: String,
    pub hero_slug: String,
    pub source_vpk_path: PathBuf,
    pub source_kind: String, // "addons" | "library"
    pub pack_id: String,
    pub pack_hero_count: usize,
    pub raw_vpk_sha256: String,
    pub slice_sha256: String,
    pub slice_byte_size: u64,
    pub has_visuals: bool,
    pub has_audio: bool,
    pub safety_ok: bool,
    pub skin_safety_ok: bool,
    pub audio_safety_ok: bool,
    pub corrupt: bool,
    pub safety_reason: Option<String>,
    pub safety_notes: Vec<String>,
    pub nsfw: bool,
    pub summary: HeroSliceSummary,
}

impl LocalHeroMod {
    pub fn is_local_only(&self) -> bool {
        !self.corrupt && !self.safety_ok
    }

    pub fn to_ui(&self) -> UiInstalledMod {
        UiInstalledMod {
            id: self.id.clone(),
            name: self.display_name.clone(),
            slice_sha256: self.slice_sha256.clone(),
            has_visuals: self.has_visuals,
            has_audio: self.has_audio,
            safety_ok: self.safety_ok,
            skin_safety_ok: self.skin_safety_ok,
            audio_safety_ok: self.audio_safety_ok,
            local_only: self.is_local_only(),
            corrupt: self.corrupt,
            safety_reason: self.safety_reason.clone(),
            nsfw: self.nsfw,
            source_kind: self.source_kind.clone(),
            pack_id: Some(self.pack_id.clone()),
            pack_hero_count: self.pack_hero_count,
        }
    }
}

#[derive(Debug, Clone)]
pub struct LocalUniversalPack {
    pub pack_id: String,
    pub display_name: String,
    pub source_vpk_path: PathBuf,
    pub source_kind: String, // "addons" | "library"
    pub raw_vpk_sha256: String,
    /// `hero_slug` -> `LocalHeroMod.id` inside this pack.
    pub hero_mods: BTreeMap<String, String>,
    pub has_visuals: bool,
    pub has_audio: bool,
    pub safety_ok: bool,
    pub unsafe_hero_count: usize,
    pub nsfw: bool,
}

#[derive(Debug, Clone, Default)]
pub struct LocalModLibrary {
    /// `hero_slug` -> list of installed/available mods (in load-order priority).
    pub by_hero: BTreeMap<String, Vec<LocalHeroMod>>,
    /// Multi-hero universal packs (any source VPK touching 2+ heroes).
    pub universal_packs: Vec<LocalUniversalPack>,
    /// Cached opened VPK archives by path so live hot-swapping doesn't re-parse directory trees.
    pub archives: BTreeMap<PathBuf, Arc<VpkArchive>>,
}

struct ParsedCandidate {
    vpk_path: PathBuf,
    source_kind: String,
    vpk: Arc<VpkArchive>,
    cls: synclock_safety::classifier::VpkClassification,
    embedded_title: Option<String>,
    file_name_lower: String,
    base_name: String,
    mtime: Option<SystemTime>,
}

impl LocalModLibrary {
    /// Scans `addons_dir` (`pak*_dir.vpk`) and `library_dir` (`*.vpk`), classifying per-hero
    /// mods and running deterministic binary safety checks on each slice.
    pub fn scan(
        stock: &VpkArchive,
        catalog: &HeroCatalog,
        sound_plans: &BTreeMap<String, HeroSoundSlotPlan>,
        addons_dir: &Path,
        library_dir: &Path,
        policy: &SafetyPolicy,
    ) -> Result<Self> {
        let mut lib = Self::default();
        let mut candidates: Vec<(PathBuf, String)> = Vec::new();

        let mods_txt_path = addons_dir.join("mods.txt");
        let addon_manifest_names = parse_addons_mods_txt(&mods_txt_path);
        let mods_txt_mtime = std::fs::metadata(&mods_txt_path)
            .ok()
            .and_then(|m| m.modified().ok());
        let mod_mgr = load_mod_manager_titles(addons_dir);

        if addons_dir.exists() {
            let mut vpk_paths: Vec<PathBuf> = std::fs::read_dir(addons_dir)?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.file_name()
                        .and_then(|s| s.to_str())
                        .is_some_and(|n| n.starts_with("pak") && n.ends_with("_dir.vpk"))
                })
                .collect();
            vpk_paths.sort();
            for p in vpk_paths {
                candidates.push((p, "addons".into()));
            }
        }

        if library_dir.exists() {
            let mut lib_paths: Vec<PathBuf> = std::fs::read_dir(library_dir)?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.file_name()
                        .and_then(|s| s.to_str())
                        .is_some_and(|n| n.ends_with(".vpk"))
                })
                .collect();
            lib_paths.sort();
            for p in lib_paths {
                candidates.push((p, "library".into()));
            }
        }

        // First pass: open & classify VPKs and collect embedded titles so we can detect stale `mods.txt`.
        let mut parsed_candidates = Vec::new();
        let mut mods_txt_stale = false;

        for (vpk_path, source_kind) in candidates {
            let Ok(vpk) = VpkArchive::open(&vpk_path) else {
                continue;
            };
            let embedded_title = extract_vpk_embedded_title(&vpk);
            let file_name_lower = vpk_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();

            if source_kind == "addons"
                && let Some(ref emb) = embedded_title
                && let Some(txt_title) = addon_manifest_names.get(&file_name_lower)
                && !titles_loosely_agree(emb, txt_title)
            {
                mods_txt_stale = true;
            }

            let Ok(cls) = classify_vpk(catalog, &vpk) else {
                continue;
            };
            if cls.heroes.is_empty() {
                continue;
            }

            let base_name = vpk_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("mod")
                .trim_end_matches("_dir")
                .to_string();
            let mtime = std::fs::metadata(&vpk_path)
                .ok()
                .and_then(|m| m.modified().ok());

            parsed_candidates.push(ParsedCandidate {
                vpk_path,
                source_kind,
                vpk: Arc::new(vpk),
                cls,
                embedded_title,
                file_name_lower,
                base_name,
                mtime,
            });
        }

        for cand in parsed_candidates {
            let vpk_sha_lower = cand.cls.vpk_sha256.to_ascii_lowercase();
            let manager_title = mod_mgr
                .by_sha256
                .get(&vpk_sha_lower)
                .cloned()
                .or_else(|| {
                    if cand.source_kind == "addons" {
                        mod_mgr.by_filename.get(&cand.file_name_lower).cloned()
                    } else {
                        None
                    }
                });

            let fresh_mods_txt_title = if cand.source_kind == "addons" && !mods_txt_stale {
                let vpk_newer_than_txt = match (cand.mtime, mods_txt_mtime) {
                    (Some(vm), Some(tm)) => {
                        vm.duration_since(tm).unwrap_or(Duration::ZERO) > Duration::from_secs(60)
                    }
                    _ => false,
                };
                if vpk_newer_than_txt {
                    None
                } else {
                    addon_manifest_names.get(&cand.file_name_lower).cloned()
                }
            } else {
                None
            };

            let resolved_meta_title = cand
                .embedded_title
                .or(manager_title)
                .or(fresh_mods_txt_title);

            lib.archives
                .insert(cand.vpk_path.clone(), Arc::clone(&cand.vpk));

            let pack_id = format!("pack:{}", &cand.cls.vpk_sha256[..12]);
            let hero_count_raw = cand.cls.heroes.len();
            let mut pack_entries: Vec<LocalHeroMod> = Vec::new();

            for (slug, summary) in cand.cls.heroes {
                let Some(hero_info) = catalog.get(&slug) else {
                    continue;
                };
                // Only hero models/materials/textures are swappable via the Skin slot; skip
                // particle-only global config VPKs (e.g. Particle Pruning) that have neither
                // swappable hero skin assets nor hero audio.
                let has_skin = !summary.model_files.is_empty()
                    || !summary.material_files.is_empty()
                    || !summary.texture_files.is_empty();
                let has_audio = summary.has_audio();
                if !has_skin && !has_audio {
                    continue;
                }

                let validation = inspect_and_validate_slice(
                    stock,
                    &cand.vpk,
                    hero_info,
                    sound_plans.get(&slug),
                    &summary,
                    policy,
                );

                let id = format!("{slug}:{}", &validation.slice_sha256[..12]);
                let raw_display_name = resolve_friendly_mod_name(
                    resolved_meta_title.as_deref(),
                    &cand.base_name,
                    Some(hero_info.display_name.as_str()),
                    hero_count_raw,
                    has_skin,
                    has_audio,
                    &summary,
                );
                let display_name = sanitize_display_text(&raw_display_name, 64);

                pack_entries.push(LocalHeroMod {
                    id,
                    display_name,
                    hero_slug: slug,
                    source_vpk_path: cand.vpk_path.clone(),
                    source_kind: cand.source_kind.clone(),
                    pack_id: pack_id.clone(),
                    pack_hero_count: 1,
                    raw_vpk_sha256: cand.cls.vpk_sha256.clone(),
                    slice_sha256: validation.slice_sha256,
                    slice_byte_size: summary.total_bytes,
                    has_visuals: has_skin,
                    has_audio,
                    safety_ok: validation.safety_ok,
                    skin_safety_ok: validation.skin_safety_ok,
                    audio_safety_ok: validation.audio_safety_ok,
                    corrupt: validation.corrupt,
                    safety_reason: validation.safety_reason,
                    safety_notes: validation.safety_notes,
                    nsfw: false,
                    summary,
                });
            }

            if pack_entries.is_empty() {
                lib.archives.remove(&cand.vpk_path);
                continue;
            }

            let pack_hero_count = pack_entries.len();
            if pack_hero_count >= 2 {
                let pack_has_visuals = pack_entries.iter().any(|e| e.has_visuals);
                let pack_has_audio = pack_entries.iter().any(|e| e.has_audio);
                let unsafe_hero_count = pack_entries.iter().filter(|e| !e.safety_ok).count();
                let pack_nsfw = pack_entries.iter().any(|e| e.nsfw);
                let empty_summary = HeroSliceSummary::default();
                let pack_raw_name = resolve_friendly_mod_name(
                    resolved_meta_title.as_deref(),
                    &cand.base_name,
                    None,
                    pack_hero_count,
                    pack_has_visuals,
                    pack_has_audio,
                    &empty_summary,
                );
                let pack_display_name = sanitize_display_text(&pack_raw_name, 64);
                let hero_mods: BTreeMap<String, String> = pack_entries
                    .iter()
                    .map(|e| (e.hero_slug.clone(), e.id.clone()))
                    .collect();
                lib.universal_packs.push(LocalUniversalPack {
                    pack_id: pack_id.clone(),
                    display_name: pack_display_name,
                    source_vpk_path: cand.vpk_path.clone(),
                    source_kind: cand.source_kind.clone(),
                    raw_vpk_sha256: cand.cls.vpk_sha256.clone(),
                    hero_mods,
                    has_visuals: pack_has_visuals,
                    has_audio: pack_has_audio,
                    safety_ok: unsafe_hero_count == 0,
                    unsafe_hero_count,
                    nsfw: pack_nsfw,
                });
            }

            for mut entry in pack_entries {
                entry.pack_hero_count = pack_hero_count;
                let slug = entry.hero_slug.clone();
                lib.by_hero.entry(slug).or_default().push(entry);
            }
        }

        lib.universal_packs.sort_by(|a, b| {
            b.hero_mods
                .len()
                .cmp(&a.hero_mods.len())
                .then_with(|| {
                    a.display_name
                        .to_ascii_lowercase()
                        .cmp(&b.display_name.to_ascii_lowercase())
                })
        });

        Ok(lib)
    }

    pub fn find_mod(&self, slug: &str, mod_id: &str) -> Option<&LocalHeroMod> {
        self.by_hero
            .get(slug)?
            .iter()
            .find(|m| m.id == mod_id)
    }

    pub fn find_universal_pack(&self, pack_id: &str) -> Option<&LocalUniversalPack> {
        self.universal_packs.iter().find(|p| p.pack_id == pack_id)
    }

    /// Exports a self-contained single-hero VPK v2 (inline archive `0x7FFF`, valid `0x55AA1234`
    /// magic) containing strictly that hero's files, ready for deduplicated R2 upload.
    pub fn export_hero_slice_vpk(&self, local_mod: &LocalHeroMod) -> Result<(Vec<u8>, String)> {
        let vpk = self
            .archives
            .get(&local_mod.source_vpk_path)
            .ok_or_else(|| Error::InvalidConfig("source VPK archive not cached".into()))?;

        let mut all_paths: Vec<&str> = Vec::new();
        for list in [
            &local_mod.summary.model_files,
            &local_mod.summary.material_files,
            &local_mod.summary.texture_files,
            &local_mod.summary.sound_files,
            &local_mod.summary.particle_files,
            &local_mod.summary.other_files,
        ] {
            for p in list {
                all_paths.push(p.as_str());
            }
        }
        all_paths.sort_unstable();
        all_paths.dedup();

        let mut specs = Vec::with_capacity(all_paths.len());
        let mut inline_data = Vec::new();
        for p in all_paths {
            let bytes = vpk.read_entry(p)?;
            let offset = u32::try_from(inline_data.len())
                .map_err(|_| Error::InvalidConfig("hero slice exceeds 4 GiB".into()))?;
            let len = u32::try_from(bytes.len())
                .map_err(|_| Error::InvalidConfig("hero file exceeds 4 GiB".into()))?;
            specs.push(VpkDirSpec {
                path: p.to_string(),
                crc32: crc32(&bytes),
                archive_index: VPK_INLINE_ARCHIVE,
                entry_offset: offset,
                entry_length: len,
            });
            inline_data.extend_from_slice(&bytes);
        }

        let vpk_bytes = build_vpk_v2_dir(&specs, &inline_data)?;
        let sha = hex_sha256(&vpk_bytes);
        Ok((vpk_bytes, sha))
    }

    /// Exports a single-hero inline VPK v2 combining an active Skin mod and/or Audio mod.
    /// If both refer to the same mod (or only one is set), delegates directly to `export_hero_slice_vpk`.
    pub fn export_combined_hero_slice_vpk(
        &self,
        skin_mod: Option<&LocalHeroMod>,
        audio_mod: Option<&LocalHeroMod>,
    ) -> Result<(Vec<u8>, String)> {
        match (skin_mod, audio_mod) {
            (None, None) => Err(Error::InvalidConfig("no active hero mod to export".into())),
            (Some(m), None) if !m.has_audio => self.export_hero_slice_vpk(m),
            (None, Some(m)) if !m.has_visuals => self.export_hero_slice_vpk(m),
            (Some(s), Some(a)) if s.id == a.id => self.export_hero_slice_vpk(s),
            (skin_opt, audio_opt) => {
                let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
                if let Some(s) = skin_opt {
                    let skin_vpk = self
                        .archives
                        .get(&s.source_vpk_path)
                        .ok_or_else(|| Error::InvalidConfig("skin VPK archive not cached".into()))?;
                    for list in [
                        &s.summary.model_files,
                        &s.summary.material_files,
                        &s.summary.texture_files,
                        &s.summary.particle_files,
                        &s.summary.other_files,
                    ] {
                        for p in list {
                            if let Ok(bytes) = skin_vpk.read_entry(p) {
                                files.insert(p.clone(), bytes);
                            }
                        }
                    }
                }
                if let Some(a) = audio_opt {
                    let audio_vpk = self
                        .archives
                        .get(&a.source_vpk_path)
                        .ok_or_else(|| Error::InvalidConfig("audio VPK archive not cached".into()))?;
                    for p in &a.summary.sound_files {
                        if let Ok(bytes) = audio_vpk.read_entry(p) {
                            files.insert(p.clone(), bytes);
                        }
                    }
                }

                let mut specs = Vec::with_capacity(files.len());
                let mut inline_data = Vec::new();
                for (path, bytes) in files {
                    let offset = u32::try_from(inline_data.len())
                        .map_err(|_| Error::InvalidConfig("hero slice exceeds 4 GiB".into()))?;
                    let len = u32::try_from(bytes.len())
                        .map_err(|_| Error::InvalidConfig("hero file exceeds 4 GiB".into()))?;
                    specs.push(VpkDirSpec {
                        path,
                        crc32: crc32(&bytes),
                        archive_index: VPK_INLINE_ARCHIVE,
                        entry_offset: offset,
                        entry_length: len,
                    });
                    inline_data.extend_from_slice(&bytes);
                }

                let vpk_bytes = build_vpk_v2_dir(&specs, &inline_data)?;
                let sha = hex_sha256(&vpk_bytes);
                Ok((vpk_bytes, sha))
            }
        }
    }
}

#[derive(Default)]
struct ModManagerTitleIndex {
    by_sha256: HashMap<String, String>,
    by_filename: HashMap<String, String>,
}

fn load_mod_manager_titles(addons_dir: &Path) -> ModManagerTitleIndex {
    let mut index = ModManagerTitleIndex::default();

    // 1. Scan execs Deadlock profiles (`<data>/execs/deadlock/profiles/*/manifest.json`).
    let mut execs_bases: Vec<PathBuf> = Vec::new();
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.trim().is_empty()
    {
        execs_bases.push(PathBuf::from(xdg).join("execs/deadlock"));
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        execs_bases.push(PathBuf::from(&home).join(".local/share/execs/deadlock"));
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA")
        && !local.trim().is_empty()
    {
        execs_bases.push(PathBuf::from(&local).join("execs/deadlock"));
    }
    if let Ok(appdata) = std::env::var("APPDATA")
        && !appdata.trim().is_empty()
    {
        execs_bases.push(PathBuf::from(&appdata).join("execs/deadlock"));
    }

    for base in execs_bases {
        let profiles_dir = base.join("profiles");
        let Ok(rd) = std::fs::read_dir(&profiles_dir) else {
            continue;
        };
        let mut active_profile_id: Option<String> = None;
        if let Ok(idx_raw) = std::fs::read_to_string(profiles_dir.join("index.json"))
            && let Ok(idx_json) = serde_json::from_str::<serde_json::Value>(&idx_raw)
        {
            active_profile_id = idx_json
                .get("activeProfileId")
                .and_then(|v| v.as_str())
                .map(str::to_string);
        }

        let mut profile_dirs: Vec<PathBuf> = rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        profile_dirs.sort_by_key(|p| {
            let is_active = active_profile_id
                .as_deref()
                .is_some_and(|id| p.file_name().and_then(|s| s.to_str()) == Some(id));
            usize::from(!is_active)
        });

        for pdir in profile_dirs {
            let mpath = pdir.join("manifest.json");
            let Ok(raw) = std::fs::read_to_string(&mpath) else {
                continue;
            };
            let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw) else {
                continue;
            };
            let Some(mods) = json.get("mods").and_then(|v| v.as_array()) else {
                continue;
            };
            for m in mods {
                let Some(name) = m
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(clean_manager_title)
                else {
                    continue;
                };
                if name.is_empty() {
                    continue;
                }
                if let Some(sha) = m.get("blobSha256").and_then(|v| v.as_str()) {
                    let sha_low = sha.trim().to_ascii_lowercase();
                    if sha_low.len() == 64 {
                        index
                            .by_sha256
                            .entry(sha_low)
                            .or_insert_with(|| name.clone());
                    }
                }
            }
        }
    }

    // 2. Opportunistically inspect Deadlock Mod Manager metadata (`.dmm.json` in addons/ or config dir).
    let mut dmm_files: Vec<PathBuf> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(addons_dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.to_ascii_lowercase().ends_with(".dmm.json"))
            {
                dmm_files.push(p);
            }
        }
    }
    for cfg_base in [
        std::env::var("XDG_CONFIG_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from),
        std::env::var("HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|h| PathBuf::from(h).join(".config")),
        std::env::var("APPDATA")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from),
    ]
    .into_iter()
    .flatten()
    {
        let dmm_dir = cfg_base.join("deadlock-mod-manager");
        if let Ok(rd) = std::fs::read_dir(&dmm_dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.extension().and_then(|s| s.to_str()) == Some("json") {
                    dmm_files.push(p);
                }
            }
        }
    }

    for path in dmm_files {
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        collect_dmm_titles_recursive(&json, &mut index);
    }

    index
}

fn clean_manager_title(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((head, tail)) = trimmed.split_once(" — ") {
        let tail_trimmed = tail.trim();
        let tail_lower = tail_trimmed.to_ascii_lowercase();
        let is_install_noise = tail_trimmed.chars().count() > 36
            || tail_lower.starts_with("to install")
            || tail_lower.starts_with("install")
            || tail_lower.starts_with("extract")
            || tail_lower.starts_with("unzip")
            || tail_lower.starts_with("readme");
        if is_install_noise && !head.trim().is_empty() {
            return head.trim().to_string();
        }
    }
    trimmed.to_string()
}

fn collect_dmm_titles_recursive(val: &serde_json::Value, index: &mut ModManagerTitleIndex) {
    match val {
        serde_json::Value::Array(items) => {
            for item in items {
                collect_dmm_titles_recursive(item, index);
            }
        }
        serde_json::Value::Object(map) => {
            let title = map
                .get("name")
                .or_else(|| map.get("title"))
                .and_then(|v| v.as_str())
                .map(clean_manager_title)
                .filter(|s| !s.is_empty());
            if let Some(t) = title {
                if let Some(sha) = map
                    .get("sha256")
                    .or_else(|| map.get("blobSha256"))
                    .and_then(|v| v.as_str())
                {
                    let low = sha.trim().to_ascii_lowercase();
                    if low.len() == 64 {
                        index.by_sha256.entry(low).or_insert_with(|| t.clone());
                    }
                }
                for key in ["vpkName", "pakName", "installedName", "fileName"] {
                    if let Some(fname) = map.get(key).and_then(|v| v.as_str()) {
                        let low = fname.trim().to_ascii_lowercase();
                        if low.ends_with(".vpk") {
                            index
                                .by_filename
                                .entry(low)
                                .or_insert_with(|| t.clone());
                        }
                    }
                }
            }
            for child in map.values() {
                if child.is_array() || child.is_object() {
                    collect_dmm_titles_recursive(child, index);
                }
            }
        }
        _ => {}
    }
}

fn titles_loosely_agree(a: &str, b: &str) -> bool {
    let norm = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric() || c.is_ascii_whitespace())
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase()
    };
    let na = norm(a);
    let nb = norm(b);
    if na.is_empty() || nb.is_empty() {
        return true;
    }
    na.contains(&nb) || nb.contains(&na)
}

/// Parses CompLock Pack Builder / mod-manager `addons/mods.txt` mapping `pakNN_dir.vpk` -> friendly title.
pub fn parse_addons_mods_txt(path: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Ok(raw) = std::fs::read_to_string(path) else {
        return out;
    };
    for line in raw.lines() {
        let trimmed = line.trim();
        let Some((vpk_token, rest)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let vpk_lower = vpk_token.trim().to_ascii_lowercase();
        if !vpk_lower.ends_with(".vpk") {
            continue;
        }
        let mut title = rest.trim();
        // Strip trailing source archive hint like `(hud.vpk)` or `(nocloth_dir.vpk)`.
        if let Some(open_idx) = title.rfind('(')
            && title.ends_with(')')
        {
            let inner = &title[open_idx + 1..title.len() - 1];
            if inner.to_ascii_lowercase().ends_with(".vpk") {
                title = title[..open_idx].trim();
            }
        }
        if !title.is_empty() {
            out.insert(vpk_lower, title.to_string());
        }
    }
    out
}

/// Reads `"addonTitle"` / `addontitle` from `addoninfo.txt` inside a VPK when present.
pub fn extract_vpk_addon_title(vpk: &VpkArchive) -> Option<String> {
    let info_path = vpk
        .entries
        .keys()
        .find(|k| {
            k.eq_ignore_ascii_case("addoninfo.txt")
                || k.to_ascii_lowercase().ends_with("/addoninfo.txt")
        })?
        .clone();
    let bytes = vpk.read_entry(&info_path).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }
        let Some((key, val)) = parse_addoninfo_kv(trimmed) else {
            continue;
        };
        if key.eq_ignore_ascii_case("addontitle") && !val.is_empty() {
            return Some(val.to_string());
        }
    }
    None
}

fn extract_vpk_embedded_title(vpk: &VpkArchive) -> Option<String> {
    if let Some(title) = extract_vpk_addon_title(vpk) {
        return Some(title);
    }
    let json_path = vpk
        .entries
        .keys()
        .find(|k| {
            k.eq_ignore_ascii_case("modinfo.json")
                || k.to_ascii_lowercase().ends_with("/modinfo.json")
        })?
        .clone();
    let bytes = vpk.read_entry(&json_path).ok()?;
    let json: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    json.get("title")
        .or_else(|| json.get("name"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn parse_addoninfo_kv(line: &str) -> Option<(&str, &str)> {
    let (key, rest) = if let Some(after_q) = line.strip_prefix('"') {
        let end = after_q.find('"')?;
        (&after_q[..end], after_q[end + 1..].trim_start())
    } else {
        let end = line.find(char::is_whitespace)?;
        (&line[..end], line[end..].trim_start())
    };
    let val = if let Some(after_q) = rest.strip_prefix('"') {
        let end = after_q.find('"')?;
        &after_q[..end]
    } else {
        rest.split_whitespace().next()?
    };
    Some((key, val))
}

fn resolve_friendly_mod_name(
    metadata_title: Option<&str>,
    base_name: &str,
    hero_display_name: Option<&str>,
    hero_count: usize,
    has_visuals: bool,
    has_audio: bool,
    summary: &HeroSliceSummary,
) -> String {
    if let Some(title) = metadata_title.map(str::trim).filter(|t| !t.is_empty()) {
        return title.to_string();
    }
    if is_generic_pak_name(base_name) {
        if hero_count >= 2 {
            let kind_label = match (has_visuals, has_audio) {
                (true, true) => "Multi-Hero Skin + SFX",
                (true, false) => "Multi-Hero Skins",
                (false, true) => "Multi-Hero SFX Pack",
                (false, false) => "Multi-Hero Pack",
            };
            return format!("{kind_label} ({base_name})");
        }
        let hero_prefix = hero_display_name.unwrap_or("Hero");
        let kind_label = match (has_visuals, has_audio) {
            (true, true) => "Custom Skin + SFX",
            (true, false) => "Custom Skin",
            (false, true) => {
                let all_vo = !summary.sound_files.is_empty()
                    && summary.sound_files.iter().all(|p| p.starts_with("sounds/vo/"));
                let any_ability = summary
                    .sound_files
                    .iter()
                    .any(|p| p.starts_with("sounds/abilities/") || p.starts_with("sounds/weapons/"));
                if all_vo {
                    "Voice Pack"
                } else if any_ability {
                    "Ability SFX"
                } else {
                    "Sound Pack"
                }
            }
            (false, false) => "Mod",
        };
        return format!("{hero_prefix} {kind_label} ({base_name})");
    }
    humanize_mod_stem(base_name)
}

fn is_generic_pak_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("pak") else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

pub fn humanize_mod_stem(stem: &str) -> String {
    let mut words = Vec::new();
    for (idx, part) in stem
        .split(|c: char| c == '_' || c == '-' || c.is_whitespace())
        .filter(|p| !p.is_empty())
        .enumerate()
    {
        let upper = part.to_ascii_uppercase();
        let lower = part.to_ascii_lowercase();
        let word = match upper.as_str() {
            "SFX" | "VO" | "VFX" | "HUD" | "UI" | "HD" | "4K" | "NSFW" | "SFW" | "PS1" | "PS2" => {
                upper
            }
            _ if idx > 0
                && matches!(
                    lower.as_str(),
                    "n" | "of" | "the" | "and" | "in" | "to" | "for"
                ) =>
            {
                lower
            }
            _ => {
                let mut chars = part.chars();
                match chars.next() {
                    Some(first) => {
                        let tail = chars.as_str();
                        // Preserve intentional internal camelCase like "McGinnis", else lowercase tail.
                        let has_mixed = tail.chars().any(|c| c.is_uppercase())
                            && tail.chars().any(|c| c.is_lowercase());
                        if has_mixed {
                            format!("{}{tail}", first.to_uppercase())
                        } else {
                            format!("{}{}", first.to_uppercase(), tail.to_ascii_lowercase())
                        }
                    }
                    None => String::new(),
                }
            }
        };
        if !word.is_empty() {
            words.push(word);
        }
    }
    if words.is_empty() {
        stem.to_string()
    } else {
        words.join(" ")
    }
}

struct SliceValidation {
    slice_sha256: String,
    safety_ok: bool,
    skin_safety_ok: bool,
    audio_safety_ok: bool,
    corrupt: bool,
    safety_reason: Option<String>,
    safety_notes: Vec<String>,
}

fn is_hard_corruption(kind: &ViolationKind) -> bool {
    matches!(
        kind,
        ViolationKind::CorruptResource
            | ViolationKind::ModelInvalidBuffer
            | ViolationKind::TextureCorruptPayload
            | ViolationKind::AudioCorruptStream
    )
}

fn inspect_and_validate_slice(
    stock: &VpkArchive,
    mod_vpk: &VpkArchive,
    hero_info: &synclock_vrf::hero_catalog::HeroInfo,
    sound_plan: Option<&HeroSoundSlotPlan>,
    summary: &HeroSliceSummary,
    policy: &SafetyPolicy,
) -> SliceValidation {
    // Compute deterministic hash over sorted (path, bytes) so slice identity is stable.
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

    let mut hasher_buf = Vec::new();
    for p in &all_paths {
        hasher_buf.extend_from_slice(p.as_bytes());
        hasher_buf.push(0);
        if let Ok(b) = mod_vpk.read_entry(p) {
            hasher_buf.extend_from_slice(&(b.len() as u64).to_le_bytes());
            hasher_buf.extend_from_slice(&b);
        }
    }
    let slice_sha = hex_sha256(&hasher_buf);

    let has_skin = !summary.model_files.is_empty()
        || !summary.material_files.is_empty()
        || !summary.texture_files.is_empty();
    let has_audio = summary.has_audio();

    let stock_model = hero_info
        .roots
        .model_vmdl_c
        .as_deref()
        .and_then(|p| stock.read_entry(p).ok());

    let mut safety_notes: Vec<String> = Vec::new();
    let mut first_reason: Option<String> = None;
    let mut corrupt = false;

    // 1. Validate Skin / Visuals independently.
    let mut skin_safety_ok = true;
    if has_skin {
        let visual_roots = HeroRootPaths {
            slug: hero_info.roots.slug.clone(),
            model_vmdl_c: hero_info.roots.model_vmdl_c.clone(),
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        match remap_hero_mod(stock, mod_vpk, &visual_roots, 0) {
            Ok(bundle) => {
                let rep = validate_hero_files(
                    policy,
                    &bundle.files,
                    stock_model.as_deref(),
                    Some(stock),
                    None,
                );
                if !rep.passed {
                    skin_safety_ok = false;
                    for v in &rep.violations {
                        if is_hard_corruption(&v.kind) {
                            corrupt = true;
                        }
                        if first_reason.is_none() {
                            first_reason = Some(v.detail.clone());
                        }
                        safety_notes.push(format!("{:?}: {}", v.kind, v.detail));
                    }
                }
            }
            Err(e) => {
                skin_safety_ok = false;
                corrupt = true;
                let msg = format!("Skin remap failed: {e}");
                if first_reason.is_none() {
                    first_reason = Some(msg.clone());
                }
                safety_notes.push(msg);
            }
        }
    }

    // 2. Validate Audio (ability/weapon + VO) independently.
    let mut audio_safety_ok = true;
    if has_audio {
        let mut audio_files = BTreeMap::new();
        let mut stock_sound_lookup = BTreeMap::new();

        if let Some(plan) = sound_plan {
            match plan.materialize_mod_overrides(0, mod_vpk) {
                Ok((files, _)) => {
                    for (stock_logical, stem) in &plan.stock_to_slot_stem {
                        let slot_p = format!("sounds/synclock/{}/r0/{stem}_c", hero_info.slug);
                        if files.contains_key(&slot_p) {
                            stock_sound_lookup.insert(slot_p, format!("{stock_logical}_c"));
                        }
                    }
                    audio_files.extend(files);
                }
                Err(e) => {
                    audio_safety_ok = false;
                    corrupt = true;
                    let msg = format!("Audio materialize failed: {e}");
                    if first_reason.is_none() {
                        first_reason = Some(msg.clone());
                    }
                    safety_notes.push(msg);
                }
            }
        } else if hero_info.roots.hero_soundevents_c.is_some() {
            let hero_se_roots = HeroRootPaths {
                slug: hero_info.roots.slug.clone(),
                model_vmdl_c: None,
                hero_soundevents_c: hero_info.roots.hero_soundevents_c.clone(),
                vo_soundevents_c: None,
            };
            if let Ok(bundle) = remap_hero_mod(stock, mod_vpk, &hero_se_roots, 0) {
                audio_files.extend(bundle.files);
            }
        }

        if hero_info.roots.vo_soundevents_c.is_some() {
            let vo_roots = HeroRootPaths {
                slug: hero_info.roots.slug.clone(),
                model_vmdl_c: None,
                hero_soundevents_c: None,
                vo_soundevents_c: hero_info.roots.vo_soundevents_c.clone(),
            };
            match remap_hero_mod(stock, mod_vpk, &vo_roots, 0) {
                Ok(bundle) => {
                    audio_files.extend(bundle.files);
                }
                Err(e) => {
                    audio_safety_ok = false;
                    corrupt = true;
                    let msg = format!("VO remap failed: {e}");
                    if first_reason.is_none() {
                        first_reason = Some(msg.clone());
                    }
                    safety_notes.push(msg);
                }
            }
        }

        if !audio_files.is_empty() {
            let rep = validate_hero_files(
                policy,
                &audio_files,
                None,
                Some(stock),
                Some(&stock_sound_lookup),
            );
            if !rep.passed {
                audio_safety_ok = false;
                for v in &rep.violations {
                    if is_hard_corruption(&v.kind) {
                        corrupt = true;
                    }
                    if first_reason.is_none() {
                        first_reason = Some(v.detail.clone());
                    }
                    safety_notes.push(format!("{:?}: {}", v.kind, v.detail));
                }
            }
        }
    }

    // 3. Enforce raw slice size cap for online sync even when individual slots pass.
    if summary.total_bytes > policy.max_bundle_bytes as u64 {
        let detail = format!(
            "Slice {:.1} MiB exceeds {} MiB online sync cap",
            summary.total_bytes as f64 / (1024.0 * 1024.0),
            policy.max_bundle_bytes / (1024 * 1024)
        );
        if has_skin && (!has_audio || !summary.texture_files.is_empty() || !summary.model_files.is_empty()) {
            skin_safety_ok = false;
        }
        if has_audio {
            audio_safety_ok = false;
        }
        if first_reason.is_none() {
            first_reason = Some(detail.clone());
        }
        if !safety_notes.iter().any(|n| n.contains("OversizedBundle")) {
            safety_notes.push(format!("OversizedBundle: {detail}"));
        }
    }

    let safety_ok = (!has_skin || skin_safety_ok) && (!has_audio || audio_safety_ok) && !corrupt;

    SliceValidation {
        slice_sha256: slice_sha,
        safety_ok,
        skin_safety_ok,
        audio_safety_ok,
        corrupt,
        safety_reason: first_reason,
        safety_notes,
    }
}
