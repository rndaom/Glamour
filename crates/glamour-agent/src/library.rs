//! Zero-config local mod scanner (`addons/` + `glamour/library/`) and standalone hero slice exporter.
//!
//! Scans both:
//! 1. `<Deadlock>/game/citadel/addons/*.vpk` (Deadlock Mod Manager / execs / manual installs)
//! 2. `<config_dir>/library/*.vpk` (optional extra skins/SFX for the solo live no-restart switcher)
//!
//! Automatically extracts per-hero slices, runs `glamour-safety` independently for Skin vs Audio,
//! resolves friendly mod titles (embedded metadata -> mod manager manifests -> fresh `mods.txt` -> smart fallback),
//! and builds standalone deterministic `.vpk` hero slices ready for SHA-256 deduplicated R2 upload.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use sha2::{Digest, Sha256};
use glamour_safety::classifier::{HeroSliceSummary, classify_vpk, hex_sha256};
use glamour_safety::validator::{
    SafetyPolicy, ViolationKind, sanitize_display_text, validate_hero_files,
};
use glamour_vrf::hero_catalog::{HeroCatalog, is_shared_global_asset};
use glamour_vrf::remap::{HeroRootPaths, SLOT_SFX_SM_SIZE, remap_hero_mod};
use glamour_vrf::sound_switch::HeroSoundSlotPlan;
use glamour_vrf::vpk::{
    MAX_UNTRUSTED_VPK_BYTES, VPK_INLINE_ARCHIVE, VpkArchive, VpkDirSpec, build_vpk_v2_dir, crc32,
};

use crate::config::{GlamourSettings, UiInstalledMod};
use crate::identity::short_prefix;
use crate::{Error, Result};

#[path = "scan_cache.rs"]
mod scan_cache;

pub use glamour_safety::classifier::list_mod_vpks;

pub(crate) use scan_cache::validate_vpk_dir_header;
use scan_cache::{
    CachedHeroOutcome, CachedHeroSliceSummary, CachedVpkEntry, ScanCacheFile,
    compute_catalog_fingerprint, compute_policy_fingerprint, normalize_dir_prefix, probe_vpk_file,
};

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
    pub raw_vpk_byte_size: u64,
    pub slice_sha256: String,
    pub slice_byte_size: u64,
    skin_byte_size: u64,
    audio_byte_size: u64,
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
    /// Even if one slot cannot be used, the original VPK still contains both layers.
    pub fn has_both_layers(&self) -> bool {
        self.skin_byte_size > 0 && self.audio_byte_size > 0
    }

    pub fn skin_byte_size(&self) -> u64 {
        self.skin_byte_size
    }

    pub fn audio_byte_size(&self) -> u64 {
        self.audio_byte_size
    }

    pub fn is_local_only(&self) -> bool {
        if self.corrupt {
            return false;
        }
        !(self.has_visuals && self.skin_safety_ok || self.has_audio && self.audio_safety_ok)
    }

    pub fn to_ui(&self) -> UiInstalledMod {
        UiInstalledMod {
            id: self.id.clone(),
            name: self.display_name.clone(),
            slice_sha256: self.slice_sha256.clone(),
            slice_byte_size: Some(self.slice_byte_size),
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
    pub visual_hero_count: usize,
    pub audio_hero_count: usize,
    pub has_global_audio: bool,
    pub has_visuals: bool,
    pub has_audio: bool,
    pub safety_ok: bool,
    pub unsafe_hero_count: usize,
    pub nsfw: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanStats {
    pub total_vpks: usize,
    pub cache_hits: usize,
    pub cache_misses: usize,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Default)]
pub struct LocalModLibrary {
    /// `hero_slug` -> list of installed/available mods (in load-order priority).
    pub by_hero: BTreeMap<String, Vec<LocalHeroMod>>,
    /// Multi-hero universal packs (any source VPK touching 2+ heroes).
    pub universal_packs: Vec<LocalUniversalPack>,
    /// Cached opened VPK archives by path so live hot-swapping doesn't re-parse directory trees.
    pub archives: BTreeMap<PathBuf, Arc<VpkArchive>>,
    local_sounds: HashMap<String, LocalSound>,
    excluded_peer_sounds: HashMap<String, HashSet<String>>,
    pub(crate) checked_audio: BTreeMap<PathBuf, Arc<VpkArchive>>,
}

#[derive(Debug, Clone, Default)]
struct LocalSound {
    owners: Vec<String>,
    dedicated_addon: Option<Arc<VpkArchive>>,
    in_addons: bool,
    max_size: u32,
}

fn is_original_sound(path: &str) -> bool {
    path.starts_with("sounds/") && path.ends_with(".vsnd_c")
        && (!path.starts_with("sounds/vo/") || is_shared_global_asset(path))
}

struct MissWorkSlot {
    vpk: Arc<VpkArchive>,
    cache_key: String,
    file_size: u64,
    mtime_secs: i64,
    mtime_nanos: u32,
    dir_fingerprint: String,
    result: OnceLock<MissClassifyResult>,
}

enum MissClassifyResult {
    ClassifyFailed {
        embedded_title: Option<String>,
    },
    Classified(ClassifiedMiss),
}

struct HeroWorkItem {
    slug: String,
    summary: HeroSliceSummary,
    has_skin: bool,
    has_audio: bool,
}

struct ClassifiedMiss {
    vpk_sha256: String,
    embedded_title: Option<String>,
    hero_count_raw: usize,
    heroes: Vec<HeroWorkItem>,
    validations: Vec<OnceLock<SliceValidation>>,
}

#[derive(Clone, Copy)]
enum ScanTask {
    ClassifyVpk { slot_idx: usize },
    ValidateHero { slot_idx: usize, hero_idx: usize },
}

enum CandidateState {
    Unreadable,
    Hit {
        vpk_path: PathBuf,
        source_kind: String,
        file_name_lower: String,
        base_name: String,
        mtime: Option<SystemTime>,
        vpk: Option<Arc<VpkArchive>>,
        entry: CachedVpkEntry,
    },
    Miss {
        vpk_path: PathBuf,
        source_kind: String,
        file_name_lower: String,
        base_name: String,
        mtime: Option<SystemTime>,
        slot_idx: usize,
    },
}

struct ResolvedCandidate {
    vpk_path: PathBuf,
    source_kind: String,
    file_name_lower: String,
    base_name: String,
    mtime: Option<SystemTime>,
    embedded_title: Option<String>,
    vpk: Option<Arc<VpkArchive>>,
    entry: Option<CachedVpkEntry>,
}

impl LocalModLibrary {
    /// Scans `addons_dir` (`*.vpk`) and `library_dir` (`*.vpk`), classifying per-hero
    /// mods and running deterministic binary safety checks on each slice.
    pub fn scan(
        stock: &VpkArchive,
        catalog: &HeroCatalog,
        sound_plans: &BTreeMap<String, HeroSoundSlotPlan>,
        addons_dir: &Path,
        library_dir: &Path,
        policy: &SafetyPolicy,
    ) -> Result<Self> {
        let (lib, _stats) = Self::scan_with_cache(
            stock,
            catalog,
            sound_plans,
            addons_dir,
            library_dir,
            policy,
            None,
        )?;
        Ok(lib)
    }

    /// Scans `addons_dir` (`*.vpk`) and `library_dir` (`*.vpk`) with an optional
    /// persistent disk cache in `cache_dir` (`<cache_dir>/scan_cache.json`) and parallel
    /// cold classification/validation across bounded worker threads.
    pub fn scan_with_cache(
        stock: &VpkArchive,
        catalog: &HeroCatalog,
        sound_plans: &BTreeMap<String, HeroSoundSlotPlan>,
        addons_dir: &Path,
        library_dir: &Path,
        policy: &SafetyPolicy,
        cache_dir: Option<&Path>,
    ) -> Result<(Self, ScanStats)> {
        let max_workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, 8);
        Self::scan_with_cache_inner(
            stock,
            catalog,
            sound_plans,
            addons_dir,
            library_dir,
            policy,
            cache_dir,
            max_workers,
            true,
        )
    }

    /// Read-only cache scan (used by `glamour-agent doctor`): reads warm entries from
    /// `<cache_dir>/scan_cache.json` when present without creating `cache_dir` or writing back.
    pub fn scan_with_cache_readonly(
        stock: &VpkArchive,
        catalog: &HeroCatalog,
        sound_plans: &BTreeMap<String, HeroSoundSlotPlan>,
        addons_dir: &Path,
        library_dir: &Path,
        policy: &SafetyPolicy,
        cache_dir: Option<&Path>,
    ) -> Result<(Self, ScanStats)> {
        let max_workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, 8);
        Self::scan_with_cache_inner(
            stock,
            catalog,
            sound_plans,
            addons_dir,
            library_dir,
            policy,
            cache_dir,
            max_workers,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(test), allow(dead_code))]
    fn scan_with_cache_and_workers(
        stock: &VpkArchive,
        catalog: &HeroCatalog,
        sound_plans: &BTreeMap<String, HeroSoundSlotPlan>,
        addons_dir: &Path,
        library_dir: &Path,
        policy: &SafetyPolicy,
        cache_dir: Option<&Path>,
        max_workers: usize,
    ) -> Result<(Self, ScanStats)> {
        Self::scan_with_cache_inner(
            stock,
            catalog,
            sound_plans,
            addons_dir,
            library_dir,
            policy,
            cache_dir,
            max_workers,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_with_cache_inner(
        stock: &VpkArchive,
        catalog: &HeroCatalog,
        sound_plans: &BTreeMap<String, HeroSoundSlotPlan>,
        addons_dir: &Path,
        library_dir: &Path,
        policy: &SafetyPolicy,
        cache_dir: Option<&Path>,
        max_workers: usize,
        write_cache: bool,
    ) -> Result<(Self, ScanStats)> {
        let t0 = Instant::now();
        let mut lib = Self::default();
        let mut candidates: Vec<(PathBuf, String)> = Vec::new();

        let mods_txt_path = addons_dir.join("mods.txt");
        let addon_manifest_names = parse_addons_mods_txt(&mods_txt_path);
        let mods_txt_mtime = std::fs::metadata(&mods_txt_path)
            .ok()
            .and_then(|m| m.modified().ok());
        let mod_mgr = load_mod_manager_titles(addons_dir);

        let mut dir_prefixes: Vec<String> = Vec::new();
        if addons_dir.exists() {
            dir_prefixes.push(normalize_dir_prefix(addons_dir));
            let mut vpk_paths = list_mod_vpks(addons_dir)?;
            vpk_paths.sort_by(|a, b| compare_addon_vpk_paths(a, b));
            for p in vpk_paths {
                candidates.push((p, "addons".into()));
            }
        }

        if library_dir.exists() {
            dir_prefixes.push(normalize_dir_prefix(library_dir));
            let mut lib_paths = list_mod_vpks(library_dir)?;
            lib_paths.sort_by(|a, b| compare_case_insensitive_paths(a, b));
            for p in lib_paths {
                candidates.push((p, "library".into()));
            }
        }

        let total_vpks = candidates.len();
        let (mut cache_opt, mut cache_dirty) = match cache_dir {
            Some(dir) => {
                let policy_fp = format!("independent-layers-{}", compute_policy_fingerprint(policy));
                let catalog_fp = compute_catalog_fingerprint(stock, catalog, sound_plans);
                let (cache, loaded_valid) = ScanCacheFile::load_or_empty(dir, policy_fp, catalog_fp);
                (Some(cache), !loaded_valid)
            }
            None => (None, false),
        };

        // Pass 1: Lightweight header+tree probe (never reads gigabytes of inline payload) and
        // partition candidates into warm cache hits vs. cold misses.
        let mut states: Vec<CandidateState> = Vec::with_capacity(candidates.len());
        let mut miss_slots: Vec<MissWorkSlot> = Vec::new();
        let mut seen_keys: BTreeSet<String> = BTreeSet::new();
        let mut cache_hits = 0usize;
        let mut cache_misses = 0usize;

        for (vpk_path, source_kind) in candidates {
            let Ok(probe) = probe_vpk_file(&vpk_path) else {
                cache_misses += 1;
                states.push(CandidateState::Unreadable);
                continue;
            };
            seen_keys.insert(probe.cache_key.clone());

            let file_name_lower = vpk_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let stem = vpk_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("mod");
            let base_name =
                if stem.len() > 4 && file_name_lower.ends_with("_dir.vpk") {
                    stem[..stem.len() - 4].to_string()
                } else {
                    stem.to_string()
                };
            let mtime = probe.mtime;

            let hit_entry = cache_opt.as_ref().and_then(|cache| {
                let cached = cache.entries.get(&probe.cache_key)?;
                if cached.matches_probe(&probe) && cached.is_well_formed(catalog) {
                    Some(cached.clone())
                } else {
                    None
                }
            });

            if let Some(entry) = hit_entry {
                let vpk = if entry.heroes.is_empty() && source_kind != "addons" {
                    None
                } else {
                    match probe.into_archive() {
                        Ok(archive) => Some(Arc::new(archive)),
                        Err(_) => {
                            cache_misses += 1;
                            states.push(CandidateState::Unreadable);
                            continue;
                        }
                    }
                };
                cache_hits += 1;
                states.push(CandidateState::Hit {
                    vpk_path,
                    source_kind,
                    file_name_lower,
                    base_name,
                    mtime,
                    vpk,
                    entry,
                });
            } else {
                let cache_key = probe.cache_key.clone();
                let file_size = probe.file_size;
                let mtime_secs = probe.mtime_secs;
                let mtime_nanos = probe.mtime_nanos;
                let dir_fingerprint = probe.dir_fingerprint.clone();
                let Ok(archive) = probe.into_archive() else {
                    cache_misses += 1;
                    states.push(CandidateState::Unreadable);
                    continue;
                };
                cache_misses += 1;
                let slot_idx = miss_slots.len();
                miss_slots.push(MissWorkSlot {
                    vpk: Arc::new(archive),
                    cache_key,
                    file_size,
                    mtime_secs,
                    mtime_nanos,
                    dir_fingerprint,
                    result: OnceLock::new(),
                });
                states.push(CandidateState::Miss {
                    vpk_path,
                    source_kind,
                    file_name_lower,
                    base_name,
                    mtime,
                    slot_idx,
                });
            }
        }

        // Pass 2: Execute cold VPK classification and per-hero safety validation in parallel.
        run_miss_work_pool(&miss_slots, stock, catalog, sound_plans, policy, max_workers);

        // Materialize finished miss slots into a uniform Vec indexed by original candidate order.
        let mut finished_slots: Vec<Option<MissWorkSlot>> =
            miss_slots.into_iter().map(Some).collect();
        let mut resolved: Vec<ResolvedCandidate> = Vec::with_capacity(states.len());

        for state in states {
            match state {
                CandidateState::Unreadable => {}
                CandidateState::Hit {
                    vpk_path,
                    source_kind,
                    file_name_lower,
                    base_name,
                    mtime,
                    vpk,
                    entry,
                } => {
                    let embedded_title = entry.embedded_title.clone();
                    resolved.push(ResolvedCandidate {
                        vpk_path,
                        source_kind,
                        file_name_lower,
                        base_name,
                        mtime,
                        embedded_title,
                        vpk,
                        entry: Some(entry),
                    });
                }
                CandidateState::Miss {
                    vpk_path,
                    source_kind,
                    file_name_lower,
                    base_name,
                    mtime,
                    slot_idx,
                } => {
                    let Some(slot) = finished_slots[slot_idx].take() else {
                        continue;
                    };
                    match slot.result.into_inner() {
                        Some(MissClassifyResult::ClassifyFailed { embedded_title }) => {
                            resolved.push(ResolvedCandidate {
                                vpk_path,
                                source_kind,
                                file_name_lower,
                                base_name,
                                mtime,
                                embedded_title,
                                vpk: None,
                                entry: None,
                            });
                        }
                        Some(MissClassifyResult::Classified(classified)) => {
                            let mut heroes = Vec::with_capacity(classified.heroes.len());
                            for (item, val_cell) in classified
                                .heroes
                                .into_iter()
                                .zip(classified.validations)
                            {
                                let Some(validation) = val_cell.into_inner() else {
                                    continue;
                                };
                                let summary_cached = CachedHeroSliceSummary::from(&item.summary);
                                heroes.push(CachedHeroOutcome {
                                    hero_slug: item.slug,
                                    slice_sha256: validation.slice_sha256,
                                    slice_byte_size: validation.slice_byte_size,
                                    skin_byte_size: validation.skin_byte_size,
                                    audio_byte_size: validation.audio_byte_size,
                                    has_visuals: item.has_skin
                                        && (validation.corrupt || !validation.skin_unusable),
                                    has_audio: item.has_audio
                                        && (validation.corrupt || !validation.audio_unusable),
                                    safety_ok: validation.safety_ok,
                                    skin_safety_ok: validation.skin_safety_ok,
                                    audio_safety_ok: validation.audio_safety_ok,
                                    corrupt: validation.corrupt,
                                    safety_reason: validation.safety_reason,
                                    safety_notes: validation.safety_notes,
                                    summary: summary_cached,
                                });
                            }

                            let embedded_title = classified.embedded_title;
                            let entry = CachedVpkEntry {
                                file_size: slot.file_size,
                                mtime_secs: slot.mtime_secs,
                                mtime_nanos: slot.mtime_nanos,
                                dir_fingerprint: slot.dir_fingerprint,
                                vpk_sha256: classified.vpk_sha256,
                                embedded_title: embedded_title.clone(),
                                hero_count_raw: classified.hero_count_raw,
                                heroes,
                            };

                            if let Some(ref mut cache) = cache_opt {
                                cache.entries.insert(slot.cache_key, entry.clone());
                                cache_dirty = true;
                            }

                            let vpk = if entry.heroes.is_empty() && source_kind != "addons" {
                                None
                            } else {
                                Some(slot.vpk)
                            };
                            resolved.push(ResolvedCandidate {
                                vpk_path,
                                source_kind,
                                file_name_lower,
                                base_name,
                                mtime,
                                embedded_title,
                                vpk,
                                entry: Some(entry),
                            });
                        }
                        None => {}
                    }
                }
            }
        }

        // Detect stale `mods.txt` across all openable addon VPKs (matching sequential scan).
        let mut mods_txt_stale = false;
        for cand in &resolved {
            if cand.source_kind == "addons"
                && let Some(ref emb) = cand.embedded_title
                && let Some(txt_title) = addon_manifest_names.get(&cand.file_name_lower)
                && !titles_loosely_agree(emb, txt_title)
            {
                mods_txt_stale = true;
            }
        }

        // Pass 3: Deterministically assemble `by_hero`, `universal_packs`, and `archives`,
        // disambiguating `pack_id` and `mod.id` when identical VPKs/slices exist in both
        // `addons/` and `library/`.
        let mut seen_pack_ids: HashSet<String> = HashSet::new();
        let mut seen_mod_ids: HashMap<String, HashSet<String>> = HashMap::new();
        for cand in resolved {
            let Some(entry) = cand.entry else {
                continue;
            };
            let Some(vpk) = cand.vpk else {
                continue;
            };
            // Cache a playback view separately so validation never changes upload hashes.
            let mut checked = vpk.clone();
            let invalid: Vec<_> = vpk.entries.keys().filter(|p| p.ends_with(".vsnd_c"))
                .filter(|p| !vpk.read_entry(p).is_ok_and(|raw| {
                    glamour_safety::audio_cdr::check_vsnd_stream(&raw).is_ok()
                })).cloned().collect();
            if !invalid.is_empty() {
                eprintln!("[glamour-audio] {} inconsistent clips in {}, using stock", invalid.len(), cand.file_name_lower);
                let view = Arc::make_mut(&mut checked);
                for path in invalid {
                    view.entries.remove(&path);
                }
            }
            lib.checked_audio.insert(cand.vpk_path.clone(), checked.clone());
            // Keep this index outside hero summaries, hashes and peer exports. Even
            // addon-only music/UI mods with no hero slices must retain their priority.
            let mut has_global_audio = false;
            for (path, clip) in &vpk.entries {
                if !is_original_sound(path) || !stock.entries.contains_key(path) {
                    continue;
                }
                let sound = lib.local_sounds.entry(path.clone()).or_insert_with(|| LocalSound {
                    owners: catalog.owners_of(path),
                    ..LocalSound::default()
                });
                let size = clip.entry_length.saturating_add(clip.preload.len() as u32);
                if size as usize <= glamour_vrf::vpk::MAX_SINGLE_ENTRY_BYTES {
                    sound.max_size = sound.max_size.max(size);
                }
                has_global_audio |= sound.owners.is_empty();
                if cand.source_kind == "addons" {
                    sound.in_addons = true;
                    if sound.owners.is_empty() && (entry.heroes.len() < 2
                        || !entry.heroes.iter().any(|h| h.has_audio && !h.corrupt))
                    {
                        sound.dedicated_addon.get_or_insert_with(|| Arc::clone(&checked));
                    }
                }
            }
            if entry.heroes.is_empty() {
                continue;
            }

            let vpk_sha_lower = entry.vpk_sha256.to_ascii_lowercase();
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

            let base_pack_id = format!("pack:{}", short_prefix(&entry.vpk_sha256, 12));
            let pack_id = allocate_unique_id(&mut seen_pack_ids, &base_pack_id, &cand.source_kind);
            let hero_count_raw = entry.hero_count_raw;
            let mut pack_entries: Vec<LocalHeroMod> = Vec::with_capacity(entry.heroes.len());

            for outcome in entry.heroes {
                let Some(hero_info) = catalog.get(&outcome.hero_slug) else {
                    continue;
                };
                let summary: HeroSliceSummary = outcome.summary.into();
                let base_mod_id = format!(
                    "{}:{}",
                    outcome.hero_slug,
                    short_prefix(&outcome.slice_sha256, 12)
                );
                let id = allocate_unique_id(
                    seen_mod_ids.entry(outcome.hero_slug.clone()).or_default(),
                    &base_mod_id,
                    &cand.source_kind,
                );
                let raw_display_name = resolve_friendly_mod_name(
                    resolved_meta_title.as_deref(),
                    &cand.base_name,
                    Some(hero_info.display_name.as_str()),
                    hero_count_raw,
                    outcome.has_visuals,
                    outcome.has_audio,
                    &summary,
                );
                let display_name = sanitize_display_text(&raw_display_name, 64);

                // Keep the local listing, hashes and layer limits independent of peer playback.
                if outcome.has_audio {
                    let plan = sound_plans.get(&outcome.hero_slug);
                    let mapped = plan.map(|p| p.exportable_paths(&vpk));
                    let legacy_voice = plan.is_none_or(|p| p.voice.is_none())
                        && hero_info.roots.vo_soundevents_c.is_some();
                    let legacy_sfx = plan.is_none() && hero_info.roots.hero_soundevents_c.is_some();
                    let excluded: HashSet<_> = summary.sound_files.iter().filter(|path| {
                        let voice = path.starts_with("sounds/vo/") || path.starts_with("soundevents/vo/");
                        !(mapped.as_ref().is_some_and(|set| set.contains(*path))
                            || (legacy_voice && voice)
                            || (legacy_sfx && !path.starts_with("sounds/player/")))
                    }).cloned().collect();
                    if !excluded.is_empty() {
                        lib.excluded_peer_sounds.insert(id.clone(), excluded);
                    }
                }

                pack_entries.push(LocalHeroMod {
                    id,
                    display_name,
                    hero_slug: outcome.hero_slug,
                    source_vpk_path: cand.vpk_path.clone(),
                    source_kind: cand.source_kind.clone(),
                    pack_id: pack_id.clone(),
                    pack_hero_count: 1,
                    raw_vpk_sha256: entry.vpk_sha256.clone(),
                    raw_vpk_byte_size: entry.file_size,
                    slice_sha256: outcome.slice_sha256,
                    slice_byte_size: outcome.slice_byte_size,
                    skin_byte_size: outcome.skin_byte_size,
                    audio_byte_size: outcome.audio_byte_size,
                    has_visuals: outcome.has_visuals,
                    has_audio: outcome.has_audio,
                    safety_ok: outcome.safety_ok,
                    skin_safety_ok: outcome.skin_safety_ok,
                    audio_safety_ok: outcome.audio_safety_ok,
                    corrupt: outcome.corrupt,
                    safety_reason: outcome.safety_reason,
                    safety_notes: outcome.safety_notes,
                    nsfw: false,
                    summary,
                });
            }

            if pack_entries.is_empty() {
                continue;
            }

            lib.archives.insert(cand.vpk_path.clone(), vpk);

            let pack_hero_count = pack_entries.len();
            if pack_hero_count >= 2 {
                let visual_hero_count = pack_entries.iter().filter(|e| e.has_visuals).count();
                let audio_hero_count = pack_entries.iter().filter(|e| e.has_audio).count();
                let pack_has_visuals = visual_hero_count > 0;
                let pack_has_audio = audio_hero_count > 0;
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
                    raw_vpk_sha256: entry.vpk_sha256.clone(),
                    hero_mods,
                    visual_hero_count,
                    audio_hero_count,
                    has_global_audio: pack_has_audio && has_global_audio,
                    has_visuals: pack_has_visuals,
                    has_audio: pack_has_audio,
                    safety_ok: unsafe_hero_count == 0,
                    unsafe_hero_count,
                    nsfw: pack_nsfw,
                });
            }

            for mut mod_entry in pack_entries {
                mod_entry.pack_hero_count = pack_hero_count;
                let slug = mod_entry.hero_slug.clone();
                lib.by_hero.entry(slug).or_default().push(mod_entry);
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

        if write_cache
            && let (Some(dir), Some(mut cache)) = (cache_dir, cache_opt)
        {
            let pruned = cache.prune_unseen_in_dirs(&dir_prefixes, &seen_keys);
            if cache_dirty || pruned {
                let _ = cache.save_atomic(dir);
            }
        }

        let stats = ScanStats {
            total_vpks,
            cache_hits,
            cache_misses,
            elapsed_ms: t0.elapsed().as_millis() as u64,
        };
        Ok((lib, stats))
    }

    pub fn find_mod(&self, slug: &str, mod_id: &str) -> Option<&LocalHeroMod> {
        self.by_hero
            .get(slug)?
            .iter()
            .find(|m| m.id == mod_id)
    }

    /// A saved null means vanilla. A missing slice ID can result from updating a pack,
    /// so resolve it the same way as a fresh install without rewriting the saved choice.
    pub fn selected_slot_id(
        &self,
        slug: &str,
        selection: Option<&Option<String>>,
        supports: fn(&LocalHeroMod) -> bool,
    ) -> Option<String> {
        let list = self.by_hero.get(slug)?;
        if let Some(saved) = selection {
            let id = saved.as_deref()?;
            if let Some(found) = self.find_mod(slug, id) {
                return (!found.corrupt && supports(found)).then(|| found.id.clone());
            }
        }
        list.iter()
            .filter(|m| !m.corrupt && supports(m))
            .min_by_key(|m| m.pack_hero_count > 1)
            .map(|m| m.id.clone())
    }

    pub fn selected_audio_id(&self, settings: &GlamourSettings, slug: &str) -> Option<String> {
        let saved = settings.local_selected_audio.get(slug)
            .or_else(|| settings.local_selected_mod.get(slug));
        // A missing selected pack must not silently activate its disabled competitor.
        if let Some(pack_id) = &settings.local_audio_pack
            && saved.is_none_or(|id| id.as_ref().is_some_and(|id| self.find_mod(slug, id).is_none()))
        {
            return self.by_hero.get(slug)?.iter()
                .filter(|m| !m.corrupt && m.has_audio && (m.pack_hero_count == 1 || m.pack_id == *pack_id))
                .min_by_key(|m| m.pack_hero_count > 1)
                .map(|m| m.id.clone());
        }
        self.selected_slot_id(slug, saved, |m| m.has_audio)
    }

    pub fn selected_audio_pack(&self, settings: &GlamourSettings) -> Option<&LocalUniversalPack> {
        if let Some(id) = &settings.local_audio_pack {
            return self.find_universal_pack(id).filter(|p| p.has_global_audio);
        }
        // Older settings only saved hero slots. Follow the most-used pack even
        // when another addon loads first or a dedicated mod owns some heroes.
        self.universal_packs.iter().filter(|p| p.has_global_audio)
            .filter_map(|pack| {
                let count = pack.hero_mods.iter().filter(|(slug, id)| {
                    self.selected_audio_id(settings, slug).as_ref() == Some(id)
                }).count();
                (count > 0).then_some((count, pack))
            })
            .max_by_key(|(count, _)| *count)
            .map(|(_, pack)| pack)
    }

    /// Compute this before updating hero choices so legacy selection is still resolvable.
    pub fn audio_pack_after_toggle(
        &self,
        settings: &GlamourSettings,
        pack: &LocalUniversalPack,
        enabled: bool,
    ) -> Option<String> {
        if !pack.has_global_audio {
            return None;
        }
        if enabled {
            Some(pack.pack_id.clone())
        } else if self.selected_audio_pack(settings).is_some_and(|p| p.pack_id == pack.pack_id) {
            Some("vanilla".into())
        } else {
            None
        }
    }

    /// The VPK directory is immutable after mounting. Reserve stock SFX paths
    /// up front so a later rescan can add a pack without rebuilding the mount.
    pub(crate) fn local_sound_slots(&self, stock: &VpkArchive) -> BTreeMap<String, u32> {
        stock.entries.iter().filter(|(path, _)| is_original_sound(path))
            .map(|(path, entry)| {
                let stock_len = entry.entry_length.saturating_add(entry.preload.len() as u32);
                let mod_len = self.local_sounds.get(path).map_or(0, |s| s.max_size);
                (path.clone(), stock_len.max(mod_len).max(SLOT_SFX_SM_SIZE))
            }).collect()
    }

    /// A dedicated hero selection overrides just its own clips in a full pack.
    pub(crate) fn fallback_audio_pack(
        &self,
        pack: Option<&LocalUniversalPack>,
        selected: &LocalHeroMod,
    ) -> Option<&Arc<VpkArchive>> {
        if selected.pack_hero_count != 1 {
            return None;
        }
        let pack = pack?;
        let id = pack.hero_mods.get(&selected.hero_slug)?;
        let layer = self.find_mod(&selected.hero_slug, id)?;
        if layer.corrupt || !layer.has_audio {
            return None;
        }
        self.checked_audio.get(&layer.source_vpk_path)
    }

    pub(crate) fn local_audio_sources(
        &self,
        settings: &GlamourSettings,
        stock: &Arc<VpkArchive>,
    ) -> HashMap<String, Arc<VpkArchive>> {
        let pack = self.selected_audio_pack(settings);
        let global = pack.and_then(|p| self.checked_audio.get(&p.source_vpk_path));
        let heroes: HashMap<_, _> = self.by_hero.keys().filter_map(|slug| {
            let id = self.selected_audio_id(settings, slug)?;
            let selected = self.find_mod(slug, &id)?;
            let primary = self.checked_audio.get(&selected.source_vpk_path)?;
            Some((slug, (primary, self.fallback_audio_pack(pack, selected))))
        }).collect();
        let mut sources = HashMap::new();
        for (path, sound) in &self.local_sounds {
            let selected = if !settings.enabled {
                None
            } else if sound.owners.is_empty() {
                global.filter(|vpk| vpk.entries.contains_key(path))
            } else {
                sound.owners.iter().filter_map(|slug| heroes.get(slug).copied())
                    .flat_map(|(primary, base)| std::iter::once(primary).chain(base))
                    .find(|vpk| vpk.entries.contains_key(path))
            };
            // A missing override must still mask a lower-priority addon, including
            // in a compact direct mount where omitted paths fall through to addons.
            if let Some(source) = sound.dedicated_addon.as_ref().or(selected)
                .or_else(|| sound.in_addons.then_some(stock))
            {
                sources.insert(path.clone(), Arc::clone(source));
            }
        }
        sources
    }

    pub fn find_universal_pack(&self, pack_id: &str) -> Option<&LocalUniversalPack> {
        self.universal_packs.iter().find(|p| p.pack_id == pack_id)
    }

    /// Exports a self-contained single-hero VPK v2 (inline archive `0x7FFF`, valid `0x55AA1234`
    /// magic) containing strictly that hero's files, ready for deduplicated R2 upload.
    pub fn export_hero_slice_vpk(&self, local_mod: &LocalHeroMod) -> Result<(Vec<u8>, String)> {
        self.export_combined_hero_slice_vpk(
            local_mod.has_visuals.then_some(local_mod),
            local_mod.has_audio.then_some(local_mod),
        )
    }

    /// Exports a single-hero inline VPK v2 combining an active Skin mod and/or Audio mod.
    /// A partially usable or partially selected pack must export only the requested slot.
    pub fn export_combined_hero_slice_vpk(
        &self,
        skin_mod: Option<&LocalHeroMod>,
        audio_mod: Option<&LocalHeroMod>,
    ) -> Result<(Vec<u8>, String)> {
        if skin_mod.is_some_and(|m| !m.has_visuals || m.corrupt)
            || audio_mod.is_some_and(|m| !m.has_audio || m.corrupt)
        {
            return Err(Error::InvalidConfig("requested mod slot is unavailable".into()));
        }
        if let (Some(s), Some(a)) = (skin_mod, audio_mod)
            && s.hero_slug != a.hero_slug
        {
            return Err(Error::InvalidConfig("cannot combine mods from different heroes".into()));
        }
        let mut all_paths = BTreeMap::new();
        if let Some(skin) = skin_mod {
            let vpk = self.archives.get(&skin.source_vpk_path)
                .ok_or_else(|| Error::InvalidConfig("skin VPK archive not cached".into()))?;
            for path in skin_paths(&skin.summary) {
                if path.starts_with("materials/particle/") || path.ends_with(".vpcf_c") {
                    continue;
                }
                all_paths.insert(path, vpk);
            }
        }
        if let Some(audio) = audio_mod {
            let vpk = self.archives.get(&audio.source_vpk_path)
                .ok_or_else(|| Error::InvalidConfig("audio VPK archive not cached".into()))?;
            let excluded = self.excluded_peer_sounds.get(&audio.id);
            for path in &audio.summary.sound_files {
                if excluded.is_some_and(|paths| paths.contains(path)) {
                    continue;
                }
                all_paths.insert(path.as_str(), vpk);
            }
        }
        if all_paths.is_empty() {
            return Err(Error::InvalidConfig("no active hero mod to export".into()));
        }

        let mut specs = Vec::with_capacity(all_paths.len());
        let mut inline_data = Vec::new();
        for (p, vpk) in all_paths {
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
}

fn parse_addon_pak_number(path: &Path) -> Option<u64> {
    let lower = path.file_name()?.to_str()?.to_ascii_lowercase();
    let num = lower.strip_prefix("pak")?.strip_suffix("_dir.vpk")?;
    if !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()) {
        num.parse::<u64>().ok()
    } else {
        None
    }
}

fn compare_addon_vpk_paths(a: &Path, b: &Path) -> std::cmp::Ordering {
    match (parse_addon_pak_number(a), parse_addon_pak_number(b)) {
        (Some(na), Some(nb)) => na
            .cmp(&nb)
            .then_with(|| compare_case_insensitive_paths(a, b)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => compare_case_insensitive_paths(a, b),
    }
}

fn compare_case_insensitive_paths(a: &Path, b: &Path) -> std::cmp::Ordering {
    let a_low = a
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let b_low = b
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    a_low.cmp(&b_low).then_with(|| a.cmp(b))
}

fn allocate_unique_id(seen: &mut HashSet<String>, base_id: &str, source_kind: &str) -> String {
    if seen.insert(base_id.to_string()) {
        return base_id.to_string();
    }
    let with_kind = format!("{base_id}:{source_kind}");
    if seen.insert(with_kind.clone()) {
        return with_kind;
    }
    let mut seq = 2usize;
    loop {
        let candidate = format!("{with_kind}:{seq}");
        if seen.insert(candidate.clone()) {
            return candidate;
        }
        seq += 1;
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
    slice_byte_size: u64,
    skin_byte_size: u64,
    audio_byte_size: u64,
    slice_sha256: String,
    skin_unusable: bool,
    audio_unusable: bool,
    safety_ok: bool,
    skin_safety_ok: bool,
    audio_safety_ok: bool,
    corrupt: bool,
    safety_reason: Option<String>,
    safety_notes: Vec<String>,
}

fn skin_paths(summary: &HeroSliceSummary) -> impl Iterator<Item = &str> {
    summary.model_files.iter()
        .chain(&summary.material_files)
        .chain(&summary.texture_files)
        .chain(&summary.particle_files)
        .map(String::as_str)
}

// Check the same path and entry limits peers enforce without copying the payloads.
fn inspect_layer_layout(vpk: &VpkArchive, paths: &[&str]) -> (u64, Option<String>) {
    if paths.is_empty() {
        return (0, None);
    }
    let mut size = 0u64;
    let mut specs = Vec::with_capacity(paths.len());
    for &path in paths {
        let Some(entry) = vpk.get(path) else {
            return (size, Some(format!("missing entry '{path}'")));
        };
        if entry.entry_length == 0 && entry.preload.is_empty() {
            return (size, Some(format!("empty entry '{path}'")));
        }
        size += entry.entry_length as u64 + entry.preload.len() as u64;
        specs.push(VpkDirSpec {
            path: path.into(),
            crc32: 0,
            archive_index: VPK_INLINE_ARCHIVE,
            // The peer parser requires nonempty, nonoverlapping entries.
            entry_offset: specs.len() as u32,
            entry_length: 1,
        });
    }
    let check = build_vpk_v2_dir(&specs, &vec![0; specs.len()]).and_then(|tree| {
        size += (tree.len() - specs.len()) as u64;
        VpkArchive::open_untrusted_inline_from_bytes(tree, MAX_UNTRUSTED_VPK_BYTES)
    });
    (size, check.err().map(|e| e.to_string()))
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
    hero_info: &glamour_vrf::hero_catalog::HeroInfo,
    sound_plan: Option<&HeroSoundSlotPlan>,
    summary: &HeroSliceSummary,
    policy: &SafetyPolicy,
) -> SliceValidation {
    // Compute deterministic hash over sorted (path, bytes) so slice identity is stable.
    let mut all_paths: Vec<_> = skin_paths(summary).collect();
    let (skin_byte_size, skin_layout_error) = inspect_layer_layout(mod_vpk, &all_paths);
    let sounds: Vec<_> = summary.sound_files.iter().map(String::as_str).collect();
    let (audio_byte_size, audio_layout_error) = inspect_layer_layout(mod_vpk, &sounds);
    all_paths.extend(sounds);
    all_paths.sort_unstable();

    let mut safety_notes: Vec<String> = Vec::new();
    let mut first_reason: Option<String> = None;
    let mut skin_unusable = false;
    let mut audio_unusable = false;

    let mut slice_hasher = Sha256::new();
    for p in &all_paths {
        slice_hasher.update(p.as_bytes());
        slice_hasher.update([0u8]);
        match mod_vpk.read_entry(p) {
            Ok(b) => {
                slice_hasher.update([1u8]);
                slice_hasher.update((b.len() as u64).to_le_bytes());
                slice_hasher.update(&b);
            }
            Err(e) => {
                if p.ends_with(".vsnd_c") || p.ends_with(".vsndevts_c") {
                    audio_unusable = true;
                } else {
                    skin_unusable = true;
                }
                let msg = format!("Unreadable VPK entry '{p}': {e}");
                if first_reason.is_none() {
                    first_reason = Some(msg.clone());
                }
                safety_notes.push(msg);
                slice_hasher.update([0u8]);
            }
        }
    }
    let slice_sha = scan_cache::format_hex(&slice_hasher.finalize());

    let has_skin = !summary.model_files.is_empty()
        || !summary.material_files.is_empty()
        || !summary.texture_files.is_empty();
    let has_audio = summary.has_audio();

    let stock_model = hero_info
        .roots
        .model_vmdl_c
        .as_deref()
        .and_then(|p| stock.read_entry(p).ok());

    // 1. Validate Skin / Visuals independently.
    let mut skin_safety_ok = !skin_unusable;
    if has_skin {
        let visual_roots = HeroRootPaths {
            slug: hero_info.roots.slug.clone(),
            model_vmdl_c: hero_info.roots.model_vmdl_c.clone(),
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        match remap_hero_mod(stock, mod_vpk, &visual_roots, 0) {
            Ok(bundle) if !bundle.model_remapped => {
                skin_unusable = true;
                skin_safety_ok = false;
                let msg = "No skin assets in this mod match Deadlock's current hero model".to_string();
                first_reason.get_or_insert_with(|| msg.clone());
                safety_notes.push(msg);
            }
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
                            skin_unusable = true;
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
                skin_unusable = true;
                let msg = format!("Skin remap failed: {e}");
                if first_reason.is_none() {
                    first_reason = Some(msg.clone());
                }
                safety_notes.push(msg);
            }
        }
    }

    // 2. Validate Audio (ability/weapon + VO) independently.
    let mut audio_safety_ok = !audio_unusable;
    if has_audio {
        let mut audio_files = BTreeMap::new();
        let mut stock_sound_lookup = BTreeMap::new();

        if let Some(plan) = sound_plan {
            match plan.materialize_mod_overrides_detailed(0, mod_vpk) {
                Ok(overrides) => {
                    if let Some((path, size, limit)) = overrides.skipped_oversized.first() {
                        let detail = format!(
                            "{} audio cues exceed their sound slots, including '{path}' ({size} bytes, limit {limit})",
                            overrides.skipped_oversized.len()
                        );
                        first_reason.get_or_insert_with(|| detail.clone());
                        safety_notes.push(detail);
                    }
                    let files = overrides.files;
                    stock_sound_lookup = plan.stock_sound_lookup(0, &files);
                    audio_files.extend(files);
                }
                Err(e) => {
                    audio_safety_ok = false;
                    audio_unusable = true;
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
            match remap_hero_mod(stock, mod_vpk, &hero_se_roots, 0) {
                Ok(bundle) => {
                    audio_files.extend(bundle.files);
                }
                Err(e) => {
                    audio_safety_ok = false;
                    audio_unusable = true;
                    let msg = format!("Hero soundevent remap failed: {e}");
                    if first_reason.is_none() {
                        first_reason = Some(msg.clone());
                    }
                    safety_notes.push(msg);
                }
            }
        }

        if hero_info.roots.vo_soundevents_c.is_some()
            && sound_plan.is_none_or(|plan| plan.voice.is_none())
        {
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
                    audio_unusable = true;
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
                        audio_unusable = true;
                    }
                    if first_reason.is_none() {
                        first_reason = Some(v.detail.clone());
                    }
                    safety_notes.push(format!("{:?}: {}", v.kind, v.detail));
                }
            }
        } else if !audio_unusable {
            audio_unusable = true;
            audio_safety_ok = false;
            let msg = "No audio cues in this mod match Deadlock's current hero soundevents".to_string();
            if first_reason.is_none() {
                first_reason = Some(msg.clone());
            }
            safety_notes.push(msg);
        }
    }

    // The sender can transfer skin and audio separately, including from a single pack.
    let limit = policy.max_bundle_bytes.min(MAX_UNTRUSTED_VPK_BYTES) as u64;
    for (slot, size, error, present, passed) in [
        ("Skin", skin_byte_size, skin_layout_error, has_skin, &mut skin_safety_ok),
        ("Audio", audio_byte_size, audio_layout_error, has_audio, &mut audio_safety_ok),
    ] {
        if !present {
            continue;
        }
        if let Some(error) = error {
            *passed = false;
            let detail = format!("{slot} slice cannot be opened by peers: {error}");
            first_reason.get_or_insert_with(|| detail.clone());
            safety_notes.push(detail);
        } else if size > limit {
            *passed = false;
            let detail = format!(
                "{slot} slice {:.1} MiB exceeds {} MiB online sync cap",
                size as f64 / (1024.0 * 1024.0),
                limit / (1024 * 1024)
            );
            first_reason.get_or_insert_with(|| detail.clone());
            safety_notes.push(format!("OversizedBundle: {detail}"));
        }
    }

    // Leave a wholly unsupported pack visible for diagnosis, but only let users
    // select the working slot when its companion cannot be mounted.
    let corrupt = (!has_skin || skin_unusable) && (!has_audio || audio_unusable);
    let safety_ok = !corrupt
        && (!has_skin || skin_unusable || skin_safety_ok)
        && (!has_audio || audio_unusable || audio_safety_ok);

    // The disjoint sound and visual extension groups share only the 28-byte
    // VPK header and final directory terminator when sent together.
    let slice_byte_size = match (has_skin && !skin_unusable, has_audio && !audio_unusable) {
        (true, false) => skin_byte_size,
        (false, true) => audio_byte_size,
        _ if skin_byte_size == 0 || audio_byte_size == 0 => skin_byte_size.max(audio_byte_size),
        _ => skin_byte_size.saturating_add(audio_byte_size).saturating_sub(29),
    };

    SliceValidation {
        slice_byte_size,
        skin_byte_size,
        audio_byte_size,
        slice_sha256: slice_sha,
        skin_unusable,
        audio_unusable,
        safety_ok,
        skin_safety_ok,
        audio_safety_ok,
        corrupt,
        safety_reason: first_reason,
        safety_notes,
    }
}

struct WorkQueueState {
    tasks: VecDeque<ScanTask>,
    in_flight: usize,
    aborted: bool,
}

struct InFlightGuard<'a> {
    shared: &'a (Mutex<WorkQueueState>, Condvar),
    armed: bool,
}

impl<'a> InFlightGuard<'a> {
    fn complete(mut self, new_tasks: Vec<ScanTask>) {
        self.armed = false;
        let (lock, cvar) = self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        for t in new_tasks {
            st.tasks.push_back(t);
        }
        st.in_flight = st.in_flight.saturating_sub(1);
        if !st.tasks.is_empty() || st.in_flight == 0 {
            cvar.notify_all();
        }
    }
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let (lock, cvar) = self.shared;
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            st.in_flight = st.in_flight.saturating_sub(1);
            st.aborted = true;
            cvar.notify_all();
        }
    }
}

fn execute_scan_task(
    task: ScanTask,
    miss_slots: &[MissWorkSlot],
    stock: &VpkArchive,
    catalog: &HeroCatalog,
    sound_plans: &BTreeMap<String, HeroSoundSlotPlan>,
    policy: &SafetyPolicy,
) -> Vec<ScanTask> {
    match task {
        ScanTask::ClassifyVpk { slot_idx } => {
            let slot = &miss_slots[slot_idx];
            let embedded_title = extract_vpk_embedded_title(&slot.vpk);
            let Ok(cls) = classify_vpk(catalog, &slot.vpk) else {
                let _ = slot
                    .result
                    .set(MissClassifyResult::ClassifyFailed { embedded_title });
                return Vec::new();
            };

            let hero_count_raw = cls.heroes.len();
            let mut heroes = Vec::new();
            for (slug, summary) in cls.heroes {
                if catalog.get(&slug).is_none() {
                    continue;
                }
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
                heroes.push(HeroWorkItem {
                    slug,
                    summary,
                    has_skin,
                    has_audio,
                });
            }

            // Schedule heaviest hero slices first so multi-hundred-file audio/model packs
            // fan out immediately instead of tail-stalling a single worker.
            let mut order: Vec<(usize, u64)> = heroes
                .iter()
                .enumerate()
                .map(|(i, h)| (i, h.summary.total_bytes))
                .collect();
            order.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let next_tasks: Vec<ScanTask> = order
                .into_iter()
                .map(|(hero_idx, _)| ScanTask::ValidateHero { slot_idx, hero_idx })
                .collect();

            let mut validations = Vec::with_capacity(heroes.len());
            for _ in 0..heroes.len() {
                validations.push(OnceLock::new());
            }

            let _ = slot.result.set(MissClassifyResult::Classified(ClassifiedMiss {
                vpk_sha256: cls.vpk_sha256,
                embedded_title,
                hero_count_raw,
                heroes,
                validations,
            }));

            next_tasks
        }
        ScanTask::ValidateHero { slot_idx, hero_idx } => {
            let slot = &miss_slots[slot_idx];
            if let Some(MissClassifyResult::Classified(classified)) = slot.result.get() {
                let item = &classified.heroes[hero_idx];
                if let Some(hero_info) = catalog.get(&item.slug) {
                    let validation = inspect_and_validate_slice(
                        stock,
                        &slot.vpk,
                        hero_info,
                        sound_plans.get(&item.slug),
                        &item.summary,
                        policy,
                    );
                    let _ = classified.validations[hero_idx].set(validation);
                }
            }
            Vec::new()
        }
    }
}

fn run_miss_work_pool(
    miss_slots: &[MissWorkSlot],
    stock: &VpkArchive,
    catalog: &HeroCatalog,
    sound_plans: &BTreeMap<String, HeroSoundSlotPlan>,
    policy: &SafetyPolicy,
    max_workers: usize,
) {
    if miss_slots.is_empty() {
        return;
    }

    let mut initial_order: Vec<(usize, u64)> = miss_slots
        .iter()
        .enumerate()
        .map(|(i, s)| (i, s.file_size))
        .collect();
    initial_order.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let initial_tasks: VecDeque<ScanTask> = initial_order
        .into_iter()
        .map(|(slot_idx, _)| ScanTask::ClassifyVpk { slot_idx })
        .collect();

    let single_tiny = miss_slots.len() == 1 && miss_slots[0].vpk.entries.len() < 16;
    let num_workers = if single_tiny {
        1
    } else {
        max_workers.clamp(1, 8)
    };

    if num_workers <= 1 {
        let mut queue = initial_tasks;
        while let Some(task) = queue.pop_front() {
            let spawned = execute_scan_task(task, miss_slots, stock, catalog, sound_plans, policy);
            queue.extend(spawned);
        }
        return;
    }

    let shared = (
        Mutex::new(WorkQueueState {
            tasks: initial_tasks,
            in_flight: 0,
            aborted: false,
        }),
        Condvar::new(),
    );

    let worker_loop = || {
        let (lock, cvar) = &shared;
        loop {
            let task = {
                let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if st.aborted {
                        return;
                    }
                    if let Some(t) = st.tasks.pop_front() {
                        st.in_flight += 1;
                        break t;
                    }
                    if st.in_flight == 0 {
                        return;
                    }
                    st = cvar.wait(st).unwrap_or_else(|e| e.into_inner());
                }
            };

            let guard = InFlightGuard {
                shared: &shared,
                armed: true,
            };
            let spawned = execute_scan_task(task, miss_slots, stock, catalog, sound_plans, policy);
            guard.complete(spawned);
        }
    };

    std::thread::scope(|scope| {
        for _ in 1..num_workers {
            scope.spawn(worker_loop);
        }
        worker_loop();
    });
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::fs::OpenOptions;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, SystemTime};

    use glamour_safety::validator::SafetyPolicy;
    use glamour_vrf::hero_catalog::{HeroCatalog, HeroInfo};
    use glamour_vrf::remap::HeroRootPaths;
    use glamour_vrf::vpk::{
        VPK_INLINE_ARCHIVE, VPK_SIGNATURE, VPK_TERMINATOR, VpkArchive, VpkDirSpec,
        build_vpk_v2_dir, crc32,
    };

    use super::scan_cache::{
        SCAN_CACHE_FILENAME, SCAN_CACHE_SCHEMA_VERSION, ScanCacheFile, compute_catalog_fingerprint,
        compute_policy_fingerprint, open_vpk_dir_only, validate_vpk_dir_header,
    };
    use super::{LocalHeroMod, LocalModLibrary, LocalUniversalPack};

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

    fn unique_tmp_dir(tag: &str) -> PathBuf {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "glamour_scan_cache_{tag}_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_inline_vpk(path: &Path, files: &[(&str, &[u8])]) {
        let mut specs = Vec::with_capacity(files.len());
        let mut inline_data = Vec::new();
        for &(entry_path, payload) in files {
            let offset = inline_data.len() as u32;
            let len = payload.len() as u32;
            specs.push(VpkDirSpec {
                path: entry_path.to_string(),
                crc32: crc32(payload),
                archive_index: VPK_INLINE_ARCHIVE,
                entry_offset: offset,
                entry_length: len,
            });
            inline_data.extend_from_slice(payload);
        }
        let vpk_bytes = build_vpk_v2_dir(&specs, &inline_data).unwrap();
        std::fs::write(path, vpk_bytes).unwrap();
    }

    fn build_synthetic_stock_and_catalog(base: &Path) -> (VpkArchive, HeroCatalog) {
        let stock_path = base.join("stock_pak01_dir.vpk");
        write_inline_vpk(
            &stock_path,
            &[
                ("models/heroes_wip/atlas/atlas.vmdl_c", b"STOCK_ATLAS_MODEL"),
                ("models/heroes_staging/nano/nano.vmdl_c", b"STOCK_NANO_MODEL"),
                ("models/heroes_wip/forge/forge.vmdl_c", b"STOCK_FORGE_MODEL"),
            ],
        );
        let stock = VpkArchive::open(&stock_path).unwrap();

        let make_hero = |id: u32, slug: &str, name: &str, model: &str, dir_prefix: &str| {
            HeroInfo {
                hero_id: id,
                key: format!("hero_{slug}"),
                slug: slug.into(),
                display_name: name.into(),
                portrait_image: None,
                dev_state: String::new(),
                roots: HeroRootPaths {
                    slug: slug.into(),
                    model_vmdl_c: Some(model.into()),
                    hero_soundevents_c: None,
                    vo_soundevents_c: None,
                },
                dir_prefixes: vec![
                    dir_prefix.into(),
                    format!("sounds/abilities/{slug}/"),
                ],
            }
        };

        let mut heroes = BTreeMap::new();
        heroes.insert(
            "atlas".into(),
            make_hero(
                1,
                "atlas",
                "Abrams",
                "models/heroes_wip/atlas/atlas.vmdl_c",
                "models/heroes_wip/atlas/",
            ),
        );
        heroes.insert(
            "nano".into(),
            make_hero(
                2,
                "nano",
                "Calico",
                "models/heroes_staging/nano/nano.vmdl_c",
                "models/heroes_staging/nano/",
            ),
        );
        heroes.insert(
            "forge".into(),
            make_hero(
                3,
                "forge",
                "McGinnis",
                "models/heroes_wip/forge/forge.vmdl_c",
                "models/heroes_wip/forge/",
            ),
        );

        let mut by_id = HashMap::new();
        by_id.insert(1, "atlas".into());
        by_id.insert(2, "nano".into());
        by_id.insert(3, "forge".into());

        let mut asset_owners: HashMap<String, BTreeSet<String>> = HashMap::new();
        asset_owners
            .entry("models/heroes_wip/atlas/atlas.vmdl_c".into())
            .or_default()
            .insert("atlas".into());
        asset_owners
            .entry("models/heroes_staging/nano/nano.vmdl_c".into())
            .or_default()
            .insert("nano".into());
        asset_owners
            .entry("models/heroes_wip/forge/forge.vmdl_c".into())
            .or_default()
            .insert("forge".into());

        let catalog = HeroCatalog {
            heroes,
            by_id,
            asset_owners,
        };
        (stock, catalog)
    }

    fn assert_hero_mod_eq(a: &LocalHeroMod, b: &LocalHeroMod) {
        assert_eq!(a.id, b.id);
        assert_eq!(a.display_name, b.display_name);
        assert_eq!(a.hero_slug, b.hero_slug);
        assert_eq!(a.source_vpk_path, b.source_vpk_path);
        assert_eq!(a.source_kind, b.source_kind);
        assert_eq!(a.pack_id, b.pack_id);
        assert_eq!(a.pack_hero_count, b.pack_hero_count);
        assert_eq!(a.raw_vpk_sha256, b.raw_vpk_sha256);
        assert_eq!(a.raw_vpk_byte_size, b.raw_vpk_byte_size);
        assert_eq!(a.slice_sha256, b.slice_sha256);
        assert_eq!(a.slice_byte_size, b.slice_byte_size);
        assert_eq!(a.skin_byte_size(), b.skin_byte_size());
        assert_eq!(a.audio_byte_size(), b.audio_byte_size());
        assert_eq!(a.has_visuals, b.has_visuals);
        assert_eq!(a.has_audio, b.has_audio);
        assert_eq!(a.safety_ok, b.safety_ok);
        assert_eq!(a.skin_safety_ok, b.skin_safety_ok);
        assert_eq!(a.audio_safety_ok, b.audio_safety_ok);
        assert_eq!(a.corrupt, b.corrupt);
        assert_eq!(a.safety_reason, b.safety_reason);
        assert_eq!(a.safety_notes, b.safety_notes);
        assert_eq!(a.nsfw, b.nsfw);
        assert_eq!(a.summary.hero_slug, b.summary.hero_slug);
        assert_eq!(a.summary.model_files, b.summary.model_files);
        assert_eq!(a.summary.material_files, b.summary.material_files);
        assert_eq!(a.summary.texture_files, b.summary.texture_files);
        assert_eq!(a.summary.sound_files, b.summary.sound_files);
        assert_eq!(a.summary.particle_files, b.summary.particle_files);
        assert_eq!(a.summary.other_files, b.summary.other_files);
        assert_eq!(a.summary.total_bytes, b.summary.total_bytes);
    }

    fn assert_pack_eq(a: &LocalUniversalPack, b: &LocalUniversalPack) {
        assert_eq!(a.pack_id, b.pack_id);
        assert_eq!(a.display_name, b.display_name);
        assert_eq!(a.source_vpk_path, b.source_vpk_path);
        assert_eq!(a.source_kind, b.source_kind);
        assert_eq!(a.raw_vpk_sha256, b.raw_vpk_sha256);
        assert_eq!(a.hero_mods, b.hero_mods);
        assert_eq!(a.has_visuals, b.has_visuals);
        assert_eq!(a.has_audio, b.has_audio);
        assert_eq!(a.safety_ok, b.safety_ok);
        assert_eq!(a.unsafe_hero_count, b.unsafe_hero_count);
        assert_eq!(a.nsfw, b.nsfw);
    }

    fn assert_library_eq(a: &LocalModLibrary, b: &LocalModLibrary) {
        let a_heroes: Vec<&String> = a.by_hero.keys().collect();
        let b_heroes: Vec<&String> = b.by_hero.keys().collect();
        assert_eq!(a_heroes, b_heroes);
        for slug in a_heroes {
            let am = &a.by_hero[slug];
            let bm = &b.by_hero[slug];
            assert_eq!(am.len(), bm.len(), "hero {slug} mod count mismatch");
            for (ma, mb) in am.iter().zip(bm.iter()) {
                assert_hero_mod_eq(ma, mb);
            }
        }
        assert_eq!(a.universal_packs.len(), b.universal_packs.len());
        for (pa, pb) in a.universal_packs.iter().zip(b.universal_packs.iter()) {
            assert_pack_eq(pa, pb);
        }
        let a_archives: Vec<&PathBuf> = a.archives.keys().collect();
        let b_archives: Vec<&PathBuf> = b.archives.keys().collect();
        assert_eq!(a_archives, b_archives);
    }

    #[test]
    fn layout_probe_preserves_size_and_rejects_empty_entries() {
        let base = unique_tmp_dir("layout");
        let path = base.join("test.vpk");
        write_inline_vpk(&path, &[("hero/a.vmdl_c", b"model"), ("hero/b.vmat_c", b"material")]);
        let archive = VpkArchive::open(&path).unwrap();
        assert_eq!(super::inspect_layer_layout(&archive, &["hero/a.vmdl_c", "hero/b.vmat_c"]),
            (path.metadata().unwrap().len(), None));
        write_inline_vpk(&path, &[("hero/a.vmdl_c", b"")]);
        let empty = VpkArchive::open(&path).unwrap();
        assert!(super::inspect_layer_layout(&empty, &["hero/a.vmdl_c"]).1.is_some());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn skin_export_excludes_particles_and_particle_materials() {
        let base = unique_tmp_dir("particles");
        let (stock, catalog) = build_synthetic_stock_and_catalog(&base);
        let addons = base.join("addons");
        let library = base.join("library");
        std::fs::create_dir_all(&addons).unwrap();
        std::fs::create_dir_all(&library).unwrap();
        let model = "models/heroes_wip/atlas/atlas.vmdl_c";
        let particle = "particles/atlas/test.vpcf_c";
        let material = "materials/particle/atlas/test.vmat_c";
        write_inline_vpk(&addons.join("pak01_dir.vpk"), &[
            (model, b"model"), (particle, b"effect"), (material, b"material"),
        ]);
        let lib = LocalModLibrary::scan(
            &stock, &catalog, &BTreeMap::new(), &addons, &library, &SafetyPolicy::default(),
        ).unwrap();
        // Isolate export filtering from classification and validation of synthetic payloads.
        let mut skin = lib.by_hero["atlas"][0].clone();
        skin.has_visuals = true;
        skin.corrupt = false;
        skin.summary.particle_files = vec![particle.into()];
        skin.summary.material_files = vec![material.into()];
        let (bytes, _) = lib.export_combined_hero_slice_vpk(Some(&skin), None).unwrap();
        let exported = VpkArchive::from_bytes(bytes).unwrap();
        assert!(exported.contains(model));
        assert!(!exported.contains(particle));
        assert!(!exported.contains(material));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn scan_cache_warm_hit_skips_validation_and_matches_cold_scan() {
        let base = unique_tmp_dir("warm_hit");
        let addons = base.join("addons");
        let library = base.join("library");
        let cache = base.join("cache");
        std::fs::create_dir_all(&addons).unwrap();
        std::fs::create_dir_all(&library).unwrap();

        let (stock, catalog) = build_synthetic_stock_and_catalog(&base);
        let plans = BTreeMap::new();
        let policy = SafetyPolicy::default();

        // pak01: global-only HUD file (0 heroes)
        write_inline_vpk(
            &addons.join("pak01_dir.vpk"),
            &[("panorama/layout/hud_custom.vxml_c", b"HUD_DATA")],
        );
        // pak02: single-hero Calico mod with embedded title
        let addon_txt = b"\"AddonInfo\"\n{\n    \"addonTitle\" \"Synth Calico Skin\"\n}\n";
        write_inline_vpk(
            &addons.join("pak02_dir.vpk"),
            &[
                ("addoninfo.txt", addon_txt),
                ("models/heroes_staging/nano/nano.vmdl_c", b"NANO_SKIN_V1"),
            ],
        );
        // pak03: 2-hero universal pack (atlas + forge)
        write_inline_vpk(
            &addons.join("pak03_dir.vpk"),
            &[
                ("models/heroes_wip/atlas/atlas.vmdl_c", b"ATLAS_PACK_V1"),
                ("models/heroes_wip/forge/forge.vmdl_c", b"FORGE_PACK_V1"),
            ],
        );
        // library: custom Abrams audio-only mod
        write_inline_vpk(
            &library.join("custom_abrams_sfx.vpk"),
            &[("sounds/abilities/atlas/punch.vsnd_c", b"ATLAS_SFX_V1")],
        );

        let (cold_lib, cold_stats) = LocalModLibrary::scan_with_cache(
            &stock,
            &catalog,
            &plans,
            &addons,
            &library,
            &policy,
            Some(&cache),
        )
        .unwrap();
        assert_eq!(cold_stats.total_vpks, 4);
        assert_eq!(cold_stats.cache_hits, 0);
        assert_eq!(cold_stats.cache_misses, 4);
        assert!(cache.join(SCAN_CACHE_FILENAME).is_file());
        // Global-only pak01 must NOT be retained in `archives`, while playable VPKs must be.
        assert!(!cold_lib.archives.contains_key(&addons.join("pak01_dir.vpk")));
        assert_eq!(cold_lib.archives.len(), 3);
        assert_eq!(cold_lib.universal_packs.len(), 1);

        // Warm scan: 100% cache hits and exact field-for-field library parity.
        let (warm_lib, warm_stats) = LocalModLibrary::scan_with_cache(
            &stock,
            &catalog,
            &plans,
            &addons,
            &library,
            &policy,
            Some(&cache),
        )
        .unwrap();
        assert_eq!(warm_stats.total_vpks, 4);
        assert_eq!(warm_stats.cache_hits, 4);
        assert_eq!(warm_stats.cache_misses, 0);
        assert_library_eq(&cold_lib, &warm_lib);

        // Verify opened archives in `warm_lib` can still read entries cleanly.
        let nano_vpk = warm_lib.archives.get(&addons.join("pak02_dir.vpk")).unwrap();
        assert_eq!(
            nano_vpk.read_entry("models/heroes_staging/nano/nano.vmdl_c").unwrap(),
            b"NANO_SKIN_V1"
        );

        // Prove warm cache hit genuinely skips validation by injecting a marker note directly
        // into the cached outcome on disk while preserving metadata/fingerprint.
        let cache_path = cache.join(SCAN_CACHE_FILENAME);
        let mut parsed: ScanCacheFile =
            serde_json::from_slice(&std::fs::read(&cache_path).unwrap()).unwrap();
        let mut injected = false;
        for entry in parsed.entries.values_mut() {
            for hero in &mut entry.heroes {
                if hero.hero_slug == "nano" {
                    hero.safety_notes.push("SENTINEL_CACHED_RESULT".into());
                    injected = true;
                }
            }
        }
        assert!(injected);
        std::fs::write(&cache_path, serde_json::to_vec(&parsed).unwrap()).unwrap();

        let (marker_lib, marker_stats) = LocalModLibrary::scan_with_cache(
            &stock,
            &catalog,
            &plans,
            &addons,
            &library,
            &policy,
            Some(&cache),
        )
        .unwrap();
        assert_eq!(marker_stats.cache_hits, 4);
        assert_eq!(marker_stats.cache_misses, 0);
        let nano_mod = &marker_lib.by_hero["nano"][0];
        assert!(
            nano_mod
                .safety_notes
                .iter()
                .any(|n| n == "SENTINEL_CACHED_RESULT"),
            "warm hit must reuse cached validation without re-running validator"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn scan_cache_invalidation_on_mtime_size_and_content_only_rebuilds_modified_vpk() {
        let base = unique_tmp_dir("invalidate_single");
        let addons = base.join("addons");
        let library = base.join("library");
        let cache = base.join("cache");
        std::fs::create_dir_all(&addons).unwrap();
        std::fs::create_dir_all(&library).unwrap();

        let (stock, catalog) = build_synthetic_stock_and_catalog(&base);
        let plans = BTreeMap::new();
        let policy = SafetyPolicy::default();

        let p1 = addons.join("pak01_dir.vpk");
        let p2 = addons.join("pak02_dir.vpk");
        let p3 = addons.join("pak03_dir.vpk");
        write_inline_vpk(&p1, &[("models/heroes_wip/atlas/atlas.vmdl_c", b"ATLAS_1")]);
        write_inline_vpk(&p2, &[("models/heroes_staging/nano/nano.vmdl_c", b"NANO_AAA")]);
        write_inline_vpk(&p3, &[("models/heroes_wip/forge/forge.vmdl_c", b"FORGE_1")]);

        let (lib0, s0) = LocalModLibrary::scan_with_cache(
            &stock,
            &catalog,
            &plans,
            &addons,
            &library,
            &policy,
            Some(&cache),
        )
        .unwrap();
        assert_eq!((s0.cache_hits, s0.cache_misses), (0, 3));
        let old_nano_sha = lib0.by_hero["nano"][0].slice_sha256.clone();

        // 1. Modify pak02 size & content -> only pak02 misses.
        write_inline_vpk(
            &p2,
            &[(
                "models/heroes_staging/nano/nano.vmdl_c",
                b"NANO_UPDATED_LONGER_PAYLOAD",
            )],
        );
        let (lib1, s1) = LocalModLibrary::scan_with_cache(
            &stock,
            &catalog,
            &plans,
            &addons,
            &library,
            &policy,
            Some(&cache),
        )
        .unwrap();
        assert_eq!((s1.cache_hits, s1.cache_misses), (2, 1));
        assert_ne!(lib1.by_hero["nano"][0].slice_sha256, old_nano_sha);
        let mid_nano_sha = lib1.by_hero["nano"][0].slice_sha256.clone();

        // 2. Same-size content mutation on pak02 with mtime explicitly restored to previous value!
        let prev_mtime = std::fs::metadata(&p2).unwrap().modified().unwrap();
        write_inline_vpk(
            &p2,
            &[(
                "models/heroes_staging/nano/nano.vmdl_c",
                b"NANO_MUTATED_LONGER_PAYLOAD",
            )],
        );
        OpenOptions::new()
            .write(true)
            .open(&p2)
            .unwrap()
            .set_modified(prev_mtime)
            .unwrap();
        let (lib2, s2) = LocalModLibrary::scan_with_cache(
            &stock,
            &catalog,
            &plans,
            &addons,
            &library,
            &policy,
            Some(&cache),
        )
        .unwrap();
        assert_eq!(
            (s2.cache_hits, s2.cache_misses),
            (2, 1),
            "dir_fingerprint must invalidate same-size content mutation even if mtime is unchanged"
        );
        assert_ne!(lib2.by_hero["nano"][0].slice_sha256, mid_nano_sha);

        // 3. Mtime-only change on pak03 -> only pak03 misses.
        let future = SystemTime::now() + Duration::from_secs(30);
        OpenOptions::new()
            .write(true)
            .open(&p3)
            .unwrap()
            .set_modified(future)
            .unwrap();
        let (_lib3, s3) = LocalModLibrary::scan_with_cache(
            &stock,
            &catalog,
            &plans,
            &addons,
            &library,
            &policy,
            Some(&cache),
        )
        .unwrap();
        assert_eq!((s3.cache_hits, s3.cache_misses), (2, 1));

        // 4. Subsequent run with no changes -> 3/3 hits.
        let (_lib4, s4) = LocalModLibrary::scan_with_cache(
            &stock,
            &catalog,
            &plans,
            &addons,
            &library,
            &policy,
            Some(&cache),
        )
        .unwrap();
        assert_eq!((s4.cache_hits, s4.cache_misses), (3, 0));

        // 5. Removing pak03 prunes its stale entry from scan_cache.json.
        std::fs::remove_file(&p3).unwrap();
        let (_lib5, s5) = LocalModLibrary::scan_with_cache(
            &stock,
            &catalog,
            &plans,
            &addons,
            &library,
            &policy,
            Some(&cache),
        )
        .unwrap();
        assert_eq!((s5.total_vpks, s5.cache_hits, s5.cache_misses), (2, 2, 0));
        let persisted: ScanCacheFile =
            serde_json::from_slice(&std::fs::read(cache.join(SCAN_CACHE_FILENAME)).unwrap())
                .unwrap();
        assert_eq!(persisted.entries.len(), 2);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn scan_cache_invalidates_globally_on_policy_catalog_or_schema_change() {
        let base = unique_tmp_dir("invalidate_global");
        let addons = base.join("addons");
        let library = base.join("library");
        let cache = base.join("cache");
        std::fs::create_dir_all(&addons).unwrap();
        std::fs::create_dir_all(&library).unwrap();

        let (stock, mut catalog) = build_synthetic_stock_and_catalog(&base);
        let plans = BTreeMap::new();
        let policy = SafetyPolicy::default();

        write_inline_vpk(
            &addons.join("pak01_dir.vpk"),
            &[("models/heroes_wip/atlas/atlas.vmdl_c", b"ATLAS_A")],
        );
        write_inline_vpk(
            &addons.join("pak02_dir.vpk"),
            &[("models/heroes_staging/nano/nano.vmdl_c", b"NANO_A")],
        );

        let (_, s0) = LocalModLibrary::scan_with_cache(
            &stock,
            &catalog,
            &plans,
            &addons,
            &library,
            &policy,
            Some(&cache),
        )
        .unwrap();
        assert_eq!((s0.cache_hits, s0.cache_misses), (0, 2));

        // Policy field change -> global invalidation.
        let mut strict_policy = policy.clone();
        strict_policy.max_bundle_bytes -= 1024;
        assert_ne!(
            compute_policy_fingerprint(&policy),
            compute_policy_fingerprint(&strict_policy)
        );
        let (_, s1) = LocalModLibrary::scan_with_cache(
            &stock,
            &catalog,
            &plans,
            &addons,
            &library,
            &strict_policy,
            Some(&cache),
        )
        .unwrap();
        assert_eq!((s1.cache_hits, s1.cache_misses), (0, 2));

        // Warm with strict_policy -> 2/2 hits.
        let (_, s2) = LocalModLibrary::scan_with_cache(
            &stock,
            &catalog,
            &plans,
            &addons,
            &library,
            &strict_policy,
            Some(&cache),
        )
        .unwrap();
        assert_eq!((s2.cache_hits, s2.cache_misses), (2, 0));

        // Catalog change -> global invalidation.
        let old_cat_fp = compute_catalog_fingerprint(&stock, &catalog, &plans);
        catalog
            .heroes
            .get_mut("forge")
            .unwrap()
            .dir_prefixes
            .push("sounds/vo/forge/".into());
        assert_ne!(old_cat_fp, compute_catalog_fingerprint(&stock, &catalog, &plans));
        let (_, s3) = LocalModLibrary::scan_with_cache(
            &stock,
            &catalog,
            &plans,
            &addons,
            &library,
            &strict_policy,
            Some(&cache),
        )
        .unwrap();
        assert_eq!((s3.cache_hits, s3.cache_misses), (0, 2));

        // A game update can exchange dependencies without changing their count.
        let mut changed = catalog.clone();
        let texture = "custom/paint.vtex_c";
        changed.asset_owners.insert(texture.into(), BTreeSet::from(["nano".into()]));
        let fp = compute_catalog_fingerprint(&stock, &changed, &plans);
        changed.asset_owners.insert(texture.into(), BTreeSet::from(["forge".into()]));
        assert_ne!(fp, compute_catalog_fingerprint(&stock, &changed, &plans));

        // Schema version bump on disk -> global invalidation and rewrite with current version.
        let cache_path = cache.join(SCAN_CACHE_FILENAME);
        let mut on_disk: ScanCacheFile =
            serde_json::from_slice(&std::fs::read(&cache_path).unwrap()).unwrap();
        on_disk.schema_version = SCAN_CACHE_SCHEMA_VERSION + 99;
        std::fs::write(&cache_path, serde_json::to_vec(&on_disk).unwrap()).unwrap();

        let (_, s4) = LocalModLibrary::scan_with_cache(
            &stock,
            &catalog,
            &plans,
            &addons,
            &library,
            &strict_policy,
            Some(&cache),
        )
        .unwrap();
        assert_eq!((s4.cache_hits, s4.cache_misses), (0, 2));
        let rewritten: ScanCacheFile =
            serde_json::from_slice(&std::fs::read(&cache_path).unwrap()).unwrap();
        assert_eq!(rewritten.schema_version, SCAN_CACHE_SCHEMA_VERSION);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn scan_cache_recovers_cleanly_from_corrupt_truncated_or_malformed_file() {
        let base = unique_tmp_dir("corrupt_recovery");
        let addons = base.join("addons");
        let library = base.join("library");
        let cache = base.join("cache");
        std::fs::create_dir_all(&addons).unwrap();
        std::fs::create_dir_all(&library).unwrap();
        std::fs::create_dir_all(&cache).unwrap();

        let (stock, catalog) = build_synthetic_stock_and_catalog(&base);
        let plans = BTreeMap::new();
        let policy = SafetyPolicy::default();
        write_inline_vpk(
            &addons.join("pak01_dir.vpk"),
            &[("models/heroes_wip/atlas/atlas.vmdl_c", b"ATLAS_CORRUPT_TEST")],
        );

        let cache_path = cache.join(SCAN_CACHE_FILENAME);

        // 1. Truncated JSON
        std::fs::write(&cache_path, b"{\"schema_version\": 1, \"entries\": {").unwrap();
        let (lib1, s1) = LocalModLibrary::scan_with_cache(
            &stock,
            &catalog,
            &plans,
            &addons,
            &library,
            &policy,
            Some(&cache),
        )
        .unwrap();
        assert_eq!((s1.cache_hits, s1.cache_misses), (0, 1));
        assert_eq!(lib1.by_hero["atlas"].len(), 1);

        // Now recovered and valid on warm run.
        let (_, s2) = LocalModLibrary::scan_with_cache(
            &stock,
            &catalog,
            &plans,
            &addons,
            &library,
            &policy,
            Some(&cache),
        )
        .unwrap();
        assert_eq!((s2.cache_hits, s2.cache_misses), (1, 0));

        // 2. Raw binary garbage
        std::fs::write(&cache_path, [0xFF, 0x00, 0xDE, 0xAD, 0xBE, 0xEF]).unwrap();
        let (_, s3) = LocalModLibrary::scan_with_cache(
            &stock,
            &catalog,
            &plans,
            &addons,
            &library,
            &policy,
            Some(&cache),
        )
        .unwrap();
        assert_eq!((s3.cache_hits, s3.cache_misses), (0, 1));

        // 3. Syntactically valid JSON with truncated hex SHA (must not panic on `&sha[..12]`).
        let mut bad_entry: ScanCacheFile =
            serde_json::from_slice(&std::fs::read(&cache_path).unwrap()).unwrap();
        for entry in bad_entry.entries.values_mut() {
            entry.vpk_sha256 = "short".into();
        }
        std::fs::write(&cache_path, serde_json::to_vec(&bad_entry).unwrap()).unwrap();
        let (lib4, s4) = LocalModLibrary::scan_with_cache(
            &stock,
            &catalog,
            &plans,
            &addons,
            &library,
            &policy,
            Some(&cache),
        )
        .unwrap();
        assert_eq!((s4.cache_hits, s4.cache_misses), (0, 1));
        assert_eq!(lib4.by_hero["atlas"].len(), 1);

        // 4. Unreadable cache path (directory where file is expected) still never fails scan.
        let _ = std::fs::remove_file(&cache_path);
        std::fs::create_dir_all(&cache_path).unwrap();
        let (lib5, s5) = LocalModLibrary::scan_with_cache(
            &stock,
            &catalog,
            &plans,
            &addons,
            &library,
            &policy,
            Some(&cache),
        )
        .unwrap();
        assert_eq!((s5.cache_hits, s5.cache_misses), (0, 1));
        assert_eq!(lib5.by_hero["atlas"].len(), 1);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn parallel_cold_scan_matches_single_worker_deterministic_ordering() {
        let base = unique_tmp_dir("parallel_order");
        let addons = base.join("addons");
        let library = base.join("library");
        std::fs::create_dir_all(&addons).unwrap();
        std::fs::create_dir_all(&library).unwrap();

        let (stock, catalog) = build_synthetic_stock_and_catalog(&base);
        let plans = BTreeMap::new();
        let policy = SafetyPolicy::default();

        // Varying payload sizes ensure heaviest-first worker scheduling executes out-of-order
        // relative to sorted path order.
        let big = vec![b'X'; 32 * 1024];
        let med = vec![b'Y'; 8 * 1024];
        let small = b"SMALL".as_slice();

        write_inline_vpk(
            &addons.join("pak01_dir.vpk"),
            &[("models/heroes_wip/atlas/atlas.vmdl_c", small)],
        );
        write_inline_vpk(
            &addons.join("pak02_dir.vpk"),
            &[
                ("models/heroes_wip/atlas/atlas.vmdl_c", &big),
                ("models/heroes_staging/nano/nano.vmdl_c", &med),
                ("models/heroes_wip/forge/forge.vmdl_c", small),
            ],
        );
        write_inline_vpk(
            &addons.join("pak03_dir.vpk"),
            &[("panorama/layout/global_only.vxml_c", &med)],
        );
        write_inline_vpk(
            &addons.join("pak04_dir.vpk"),
            &[
                ("models/heroes_staging/nano/nano.vmdl_c", &big),
                ("models/heroes_wip/forge/forge.vmdl_c", &med),
            ],
        );
        write_inline_vpk(
            &addons.join("pak05_dir.vpk"),
            &[
                ("models/heroes_wip/atlas/atlas.vmdl_c", &med),
                ("models/heroes_wip/forge/forge.vmdl_c", &big),
            ],
        );
        write_inline_vpk(
            &library.join("alpha_nano.vpk"),
            &[("models/heroes_staging/nano/nano.vmdl_c", small)],
        );
        write_inline_vpk(
            &library.join("zeta_pack.vpk"),
            &[
                ("models/heroes_wip/atlas/atlas.vmdl_c", &big),
                ("models/heroes_staging/nano/nano.vmdl_c", &big),
            ],
        );

        let (seq_lib, seq_stats) = LocalModLibrary::scan_with_cache_and_workers(
            &stock, &catalog, &plans, &addons, &library, &policy, None, 1,
        )
        .unwrap();
        assert_eq!(seq_stats.total_vpks, 7);
        assert_eq!(seq_stats.cache_misses, 7);
        assert_eq!(seq_lib.universal_packs.len(), 4);

        for _ in 0..3 {
            let (par_lib, par_stats) = LocalModLibrary::scan_with_cache_and_workers(
                &stock, &catalog, &plans, &addons, &library, &policy, None, 8,
            )
            .unwrap();
            assert_eq!(par_stats.total_vpks, 7);
            assert_eq!(par_stats.cache_misses, 7);
            assert_library_eq(&seq_lib, &par_lib);
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn open_vpk_dir_only_matches_vpk_archive_open_v1_and_v2_and_rejects_corrupt() {
        let base = unique_tmp_dir("dir_only_vpk");

        // 1. VPK v2 with >16 KiB inline payload (exercises head + tail sampling)
        let big_payload: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
        let v2_path = base.join("sample_v2_dir.vpk");
        write_inline_vpk(
            &v2_path,
            &[
                ("addoninfo.txt", b"title"),
                ("models/heroes_wip/atlas/atlas.vmdl_c", &big_payload),
            ],
        );
        let full_v2 = VpkArchive::open(&v2_path).unwrap();
        let fast_v2 = open_vpk_dir_only(&v2_path).unwrap();
        assert_eq!(fast_v2.version, full_v2.version);
        assert_eq!(fast_v2.tree_end, full_v2.tree_end);
        assert_eq!(fast_v2.entries.len(), full_v2.entries.len());
        for (k, expected) in &full_v2.entries {
            let actual = &fast_v2.entries[k];
            assert_eq!(actual.crc32, expected.crc32);
            assert_eq!(actual.archive_index, expected.archive_index);
            assert_eq!(actual.entry_offset, expected.entry_offset);
            assert_eq!(actual.entry_length, expected.entry_length);
            assert_eq!(actual.preload, expected.preload);
        }
        assert_eq!(
            fast_v2
                .read_entry("models/heroes_wip/atlas/atlas.vmdl_c")
                .unwrap(),
            big_payload
        );
        validate_vpk_dir_header(&v2_path).unwrap();

        // 2. VPK v1 (12-byte header + directory tree + inline payload)
        let payload_v1 = b"HELLO_VPK_V1_PAYLOAD";
        let mut tree = Vec::new();
        tree.extend_from_slice(b"txt\0");
        tree.extend_from_slice(b" \0");
        tree.extend_from_slice(b"readme\0");
        tree.extend_from_slice(&crc32(payload_v1).to_le_bytes());
        tree.extend_from_slice(&0u16.to_le_bytes()); // preload_len
        tree.extend_from_slice(&VPK_INLINE_ARCHIVE.to_le_bytes());
        tree.extend_from_slice(&0u32.to_le_bytes()); // offset
        tree.extend_from_slice(&(payload_v1.len() as u32).to_le_bytes());
        tree.extend_from_slice(&VPK_TERMINATOR.to_le_bytes());
        tree.extend_from_slice(&[0u8, 0u8, 0u8]); // end name, dir, ext

        let mut v1_bytes = Vec::new();
        v1_bytes.extend_from_slice(&VPK_SIGNATURE.to_le_bytes());
        v1_bytes.extend_from_slice(&1u32.to_le_bytes()); // version 1
        v1_bytes.extend_from_slice(&(tree.len() as u32).to_le_bytes());
        v1_bytes.extend_from_slice(&tree);
        v1_bytes.extend_from_slice(payload_v1);
        let v1_path = base.join("sample_v1_dir.vpk");
        std::fs::write(&v1_path, &v1_bytes).unwrap();

        let full_v1 = VpkArchive::open(&v1_path).unwrap();
        let fast_v1 = open_vpk_dir_only(&v1_path).unwrap();
        assert_eq!(fast_v1.version, 1);
        assert_eq!(fast_v1.tree_end, full_v1.tree_end);
        assert_eq!(fast_v1.read_entry("readme.txt").unwrap(), payload_v1);
        validate_vpk_dir_header(&v1_path).unwrap();

        // 3. Corrupt VPKs rejected identically
        let bad_sig = base.join("bad_sig.vpk");
        std::fs::write(&bad_sig, [0u8; 32]).unwrap();
        assert!(validate_vpk_dir_header(&bad_sig).is_err());

        let truncated = base.join("truncated.vpk");
        std::fs::write(&truncated, &v1_bytes[..14]).unwrap();
        assert!(validate_vpk_dir_header(&truncated).is_err());

        let _ = std::fs::remove_dir_all(&base);
    }
}
