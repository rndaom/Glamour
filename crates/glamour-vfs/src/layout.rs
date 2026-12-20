//! Pre-slotted virtual VPK layout, lazy vanilla fallback cache, and bounded map-load sync gates.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use glamour_vrf::remap::{
    HeroRootPaths, NUM_MODEL_ROTATING_GENS, NUM_SFX_ROTATING_GENS, NUM_VO_ROTATING_GENS,
    RemappedHeroBundle, SLOT_ROOT_MODEL_MIN_SIZE, SLOT_ROOT_SE_SIZE, SLOT_ROOT_VO_SE_SIZE,
    accessory_roots, accessory_slots, hero_generation_slots,
};
use glamour_vrf::vpk::{
    VPK_INLINE_ARCHIVE, VpkArchive, VpkDirSpec, build_vpk_v2_dir_with_external_preload, crc32,
    normalize_path,
};
use glamour_vrf::vrf::{align_vrf_file_size_256, is_vrf_v12};

use crate::{Error, Result};

/// Separate from all hero slots and never a peer loadout target.
pub const LOCAL_AUDIO: &str = "@local-audio";

const CHUNK_ALIGN: u64 = 4096;
const VANILLA_CACHE_MAX_ENTRIES: usize = 512;
const VANILLA_CACHE_MAX_BYTES: usize = 128 * 1024 * 1024;
const SOUND_PIN_MAX_BYTES: usize = 128 * 1024 * 1024;
const MAX_SINGLE_READ_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct VirtualSlot {
    pub path: String,
    pub offset: u64,
    pub length: u32,
    /// Number of leading bytes preloaded in `pak01_dir.vpk` (0 for legacy/non-VRF slots,
    /// 1 for VRF mmap-guarded hero chunk slots where byte 0 is guaranteed `0x00`).
    pub preload_len: u16,
}

impl VirtualSlot {
    /// Total logical file capacity (`preload_len + length`), matching VPK v2 semantics.
    pub fn logical_capacity(&self) -> usize {
        (self.length as usize).saturating_add(self.preload_len as usize)
    }
}

#[derive(Debug, Clone)]
pub struct HeroChunkLayout {
    pub slug: String,
    pub archive_index: u16,
    pub file_name: String,
    pub total_size: u64,
    /// Sorted by ascending `offset`, non-overlapping.
    pub slots: Vec<VirtualSlot>,
    /// O(1) lookup from normalized slot path -> index in `slots`.
    pub(crate) slot_by_path: HashMap<String, usize>,
    /// Slot path -> stock `pak01_dir.vpk` path for lazy vanilla fallback reads.
    pub vanilla_stock_paths: HashMap<String, String>,
}

impl HeroChunkLayout {
    fn new(slug: String, index: usize) -> Result<Self> {
        if index >= VPK_INLINE_ARCHIVE as usize {
            return Err(Error::Layout("too many virtual VPK archives".into()));
        }
        Ok(Self {
            slug,
            archive_index: index as u16,
            file_name: format!("pak01_{index:03}.vpk"),
            total_size: 0,
            slots: Vec::new(),
            slot_by_path: HashMap::new(),
            vanilla_stock_paths: HashMap::new(),
        })
    }
}

#[derive(Debug, Clone)]
pub struct HeroActiveState {
    pub visual_used: Arc<AtomicBool>,
    pub audio_used: Arc<AtomicBool>,
    pub label: String,
    pub generation: u8,
    pub model_gen: u8,
    pub sfx_gen: u8,
    pub vo_gen: u8,
    pub files: HashMap<String, Arc<Vec<u8>>>,
    // Original-path clips stay lazy, including stock masks over disabled addons.
    local_audio: HashMap<String, Arc<VpkArchive>>,
}

impl HeroActiveState {
    // Panorama and the audio thread can observe a generation change at different times.
    // Only slots assigned from stock have the same cue number across all packs.
    fn slot_payload(&self, path: &str, stable_slot: bool) -> Option<Arc<Vec<u8>>> {
        if let Some(bytes) = self.files.get(path) {
            return Some(Arc::clone(bytes));
        }
        if self.files.is_empty() {
            return None;
        }
        let current_gen = if let Some(g) = extract_sfx_slot_gen(path) {
            (g != self.sfx_gen).then_some(self.sfx_gen)?
        } else if stable_slot && extract_vo_slot_gen(path)? != self.vo_gen {
            self.vo_gen
        } else {
            return None;
        };
        let (prefix, cue) = path.rsplit_once('/')?;
        let (hero, _) = prefix.rsplit_once('/')?;
        self.files.get(&format!("{hero}/r{current_gen}/{cue}")).cloned()
    }

    pub fn vanilla() -> Self {
        Self {
            label: "vanilla".into(),
            generation: 0,
            model_gen: 0,
            sfx_gen: 0,
            vo_gen: 0,
            files: HashMap::new(),
            visual_used: Arc::default(),
            audio_used: Arc::default(),
            local_audio: HashMap::new(),
        }
    }

    pub fn from_files(
        label: impl Into<String>,
        generation: u8,
        files: BTreeMap<String, Vec<u8>>,
    ) -> Self {
        let map: HashMap<String, Arc<Vec<u8>>> = files
            .into_iter()
            .map(|(k, v)| (normalize_path(&k), Arc::new(v)))
            .collect();
        let (model_gen, sfx_gen, vo_gen) = infer_subsystem_gens(map.keys(), generation);
        Self {
            label: label.into(),
            generation,
            model_gen,
            sfx_gen,
            vo_gen,
            files: map,
            visual_used: Arc::default(),
            audio_used: Arc::default(),
            local_audio: HashMap::new(),
        }
    }

    pub fn from_files_with_gens(
        label: impl Into<String>,
        model_gen: u8,
        sfx_gen: u8,
        vo_gen: u8,
        files: BTreeMap<String, Vec<u8>>,
    ) -> Self {
        let map: HashMap<String, Arc<Vec<u8>>> = files
            .into_iter()
            .map(|(k, v)| (normalize_path(&k), Arc::new(v)))
            .collect();
        Self {
            label: label.into(),
            generation: sfx_gen,
            model_gen,
            sfx_gen,
            vo_gen,
            files: map,
            visual_used: Arc::default(),
            audio_used: Arc::default(),
            local_audio: HashMap::new(),
        }
    }

    pub fn from_bundle(
        label: impl Into<String>,
        generation: u8,
        bundle: &RemappedHeroBundle,
    ) -> Self {
        let files: HashMap<String, Arc<Vec<u8>>> = bundle
            .files
            .iter()
            .map(|(k, v)| (normalize_path(k), Arc::new(v.clone())))
            .collect();
        let (model_gen, sfx_gen, vo_gen) = infer_subsystem_gens(files.keys(), generation);
        Self {
            label: label.into(),
            generation,
            model_gen,
            sfx_gen,
            vo_gen,
            files,
            visual_used: Arc::default(),
            audio_used: Arc::default(),
            local_audio: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReadLogEntry {
    pub chunk_name: String,
    pub hero_slug: String,
    pub slot_path: String,
    pub state_label: String,
    pub slot_rel_offset: u64,
    pub read_len: usize,
    pub payload_len: usize,
}

#[derive(Debug, Clone)]
struct HeroSyncGate {
    token: u64,
    completion_token: u64,
    visual_waiting: bool,
    deadline: Instant,
    missed_window: bool,
}

#[derive(Debug, Clone)]
struct HandshakeGate {
    token: u64,
    deadline: Instant,
}

#[derive(Default)]
struct SyncGateState {
    handshake: Option<HandshakeGate>,
    heroes: HashMap<String, HeroSyncGate>,
}

impl SyncGateState {
    fn active_count(&self) -> usize {
        self.heroes.len() + usize::from(self.handshake.is_some())
    }
}

struct PayloadLruCache {
    entries: HashMap<String, (Arc<Vec<u8>>, u64)>,
    order: VecDeque<(String, u64)>,
    total_bytes: usize,
    max_bytes: usize,
    max_entries: usize,
    seq: u64,
}

impl PayloadLruCache {
    fn new(max_bytes: usize, max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
            max_bytes,
            max_entries,
            seq: 0,
        }
    }

    fn get(&mut self, key: &str) -> Option<Arc<Vec<u8>>> {
        let (arc, next_seq) = {
            let entry = self.entries.get_mut(key)?;
            self.seq = self.seq.wrapping_add(1);
            entry.1 = self.seq;
            (Arc::clone(&entry.0), self.seq)
        };
        self.order.push_back((key.to_string(), next_seq));
        if self.order.len() > self.entries.len().saturating_mul(4).saturating_add(64) {
            self.compact_order();
        }
        Some(arc)
    }

    fn remove(&mut self, key: &str) {
        if let Some((old_val, _)) = self.entries.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(old_val.len());
        }
        if self.order.len() > self.entries.len().saturating_mul(4).saturating_add(64) {
            self.compact_order();
        }
    }

    fn insert(&mut self, key: String, val: Arc<Vec<u8>>) {
        self.remove(&key);
        let val_len = val.len();
        if self.max_bytes == 0 || self.max_entries == 0 || val_len > self.max_bytes {
            return;
        }
        while !self.entries.is_empty()
            && (self.total_bytes.saturating_add(val_len) > self.max_bytes
                || self.entries.len() >= self.max_entries)
        {
            if !self.evict_one() {
                break;
            }
        }
        if self.total_bytes.saturating_add(val_len) > self.max_bytes {
            return;
        }
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        self.total_bytes = self.total_bytes.saturating_add(val_len);
        self.entries.insert(key.clone(), (val, seq));
        self.order.push_back((key, seq));
    }

    fn evict_one(&mut self) -> bool {
        while let Some((old_key, old_seq)) = self.order.pop_front() {
            let matches = self
                .entries
                .get(&old_key)
                .is_some_and(|(_, cur_seq)| *cur_seq == old_seq);
            if matches
                && let Some((removed, _)) = self.entries.remove(&old_key)
            {
                self.total_bytes = self.total_bytes.saturating_sub(removed.len());
                return true;
            }
        }
        // Fallback if order deque drained while entries remain.
        let oldest_key = self
            .entries
            .iter()
            .min_by_key(|(_, (_, s))| *s)
            .map(|(k, _)| k.clone());
        if let Some(k) = oldest_key
            && let Some((removed, _)) = self.entries.remove(&k)
        {
            self.total_bytes = self.total_bytes.saturating_sub(removed.len());
            return true;
        }
        false
    }

    fn compact_order(&mut self) {
        self.order.retain(|(k, s)| {
            self.entries
                .get(k)
                .is_some_and(|(_, cur_seq)| *cur_seq == *s)
        });
    }
}

pub type HeroVisualReadCallback = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Default)]
struct VisualReads {
    in_match: bool,
    // Outside a match, record first reads without preventing live preview swaps.
    heroes: HashMap<String, Option<Arc<HeroActiveState>>>,
    refresh_on_next_root: HashSet<String>,
}

pub type PeerSoundReader = Arc<dyn Fn(&str, &str) -> Option<Vec<u8>> + Send + Sync>;

struct SoundSource {
    archive: Arc<VpkArchive>,
    handles: Mutex<BTreeMap<u16, std::fs::File>>,
}

impl SoundSource {
    fn read(&self, path: &str) -> Option<Arc<Vec<u8>>> {
        self.archive.read_entry_cached(path, &mut lock_or_recover(&self.handles)).ok().map(Arc::new)
    }
}

#[derive(Clone)]
enum SoundRead {
    Archive(Arc<SoundSource>, String),
    Rebuilt(PeerSoundReader, String, std::sync::Weak<Vec<u8>>, u32),
    Stock(String),
    Bytes(Option<Arc<Vec<u8>>>),
}

#[derive(Default)]
struct LaunchSounds {
    paths: HashMap<String, SoundRead>,
    pinned_bytes: usize,
    effects: HashSet<(String, u8)>,
    owners: HashMap<String, String>,
}

type SoundReads = Arc<RwLock<LaunchSounds>>;

pub struct VirtualVpkBank {
    sound_reads: SoundReads,
    model_reads: RwLock<HashSet<(String, u8)>>,
    model_files: RwLock<HashMap<String, Arc<Vec<u8>>>>,
    sound_sources: Mutex<HashMap<usize, std::sync::Weak<SoundSource>>>,
    stock_handles: Mutex<BTreeMap<u16, std::fs::File>>,
    peer_sources: RwLock<HashMap<String, PeerSoundReader>>,
    pub dir_vpk_bytes: Arc<Vec<u8>>,
    pub chunks: Vec<HeroChunkLayout>,
    chunks_by_hero: HashMap<String, Vec<usize>>,
    vrf_preload_guard: bool,
    stock: Arc<VpkArchive>,
    active: RwLock<HashMap<String, Arc<HeroActiveState>>>,
    vanilla_cache: Mutex<PayloadLruCache>,
    sync_gates: Mutex<SyncGateState>,
    sync_cv: Condvar,
    next_sync_token: AtomicU64,
    active_sync_count: AtomicUsize,
    visual_reads_since_reset: RwLock<VisualReads>,
    audio_reads_since_reset: RwLock<HashSet<String>>,
    on_hero_visual_read: RwLock<Option<HeroVisualReadCallback>>,
    state_version: AtomicU64,
    created_unix_secs: u64,
    last_modified_secs: AtomicU64,
    vo_soundevents_by_hero: HashMap<String, String>,
    dynamic_vanilla_fallbacks: RwLock<HashMap<String, HashMap<String, String>>>,
    read_log: RwLock<Vec<ReadLogEntry>>,
    verbose_reads: bool,
}

impl VirtualVpkBank {
    pub fn build(
        stock: &VpkArchive,
        heroes: &[HeroRootPaths],
        num_generations: u8,
        verbose_reads: bool,
    ) -> Result<Self> {
        Self::build_with_options(
            Arc::new(stock.clone()),
            heroes,
            &BTreeMap::new(),
            &HashMap::new(),
            num_generations,
            verbose_reads,
        )
    }

    pub fn build_with_static(
        stock: &VpkArchive,
        heroes: &[HeroRootPaths],
        static_inline_files: &BTreeMap<String, Vec<u8>>,
        num_generations: u8,
        verbose_reads: bool,
    ) -> Result<Self> {
        Self::build_with_options(
            Arc::new(stock.clone()),
            heroes,
            static_inline_files,
            &HashMap::new(),
            num_generations,
            verbose_reads,
        )
    }

    /// Full production builder:
    /// - Packs `static_inline_files` (patched soundstack, multi-gen hero soundevents, Panorama UI)
    ///   inline in `pak01_dir.vpk` (`archive_index = 0x7FFF`).
    /// - Allocates virtual chunks per hero, each below the signed 2 GiB offset limit.
    ///   Slot capacity is virtual. Stock payloads are read only on demand.
    /// - Accepts `extra_vanilla_fallbacks` (`hero_slug -> (slot_path_c -> stock_vpk_path_c)`) so
    ///   unmodded sound generations lazily serve 100% stock vanilla audio.
    pub fn build_with_options(
        stock: Arc<VpkArchive>,
        heroes: &[HeroRootPaths],
        static_inline_files: &BTreeMap<String, Vec<u8>>,
        extra_vanilla_fallbacks: &HashMap<String, HashMap<String, String>>,
        num_generations: u8,
        verbose_reads: bool,
    ) -> Result<Self> {
        Self::build_with_options_and_mmap_guard(
            stock,
            heroes,
            static_inline_files,
            extra_vanilla_fallbacks,
            num_generations,
            verbose_reads,
            false,
        )
    }

    /// Production builder with optional VRF v12 `preload_bytes = 1` (`[0x00]`) mmap guard on
    /// every virtual hero chunk slot.
    ///
    /// When `vrf_preload_guard == true`, every hero chunk slot in `pak01_dir.vpk` is emitted with
    /// standard VPK v2 `preload_bytes = 1` (`[0x00]`) and all VRF v12 payloads are 256-byte
    /// `file_size`-aligned (`bytes[0] == 0x00`). Source 2's `CPackedStore::MapFile` immediately
    /// declines memory-mapping any entry with `m_nPreloadBytes != 0` and falls back to direct
    /// non-cached `ReadFile`, eliminating permanent stale Windows WinFsp `MapViewOfFile` pages.
    pub fn build_with_options_and_mmap_guard(
        stock: Arc<VpkArchive>,
        heroes: &[HeroRootPaths],
        static_inline_files: &BTreeMap<String, Vec<u8>>,
        extra_vanilla_fallbacks: &HashMap<String, HashMap<String, String>>,
        num_generations: u8,
        verbose_reads: bool,
        vrf_preload_guard: bool,
    ) -> Result<Self> {
        Self::build_layout(
            stock,
            heroes,
            static_inline_files,
            extra_vanilla_fallbacks,
            num_generations,
            verbose_reads,
            vrf_preload_guard,
            &BTreeMap::new(),
        )
    }

    /// Additional local slots shadow original VSND paths above addons. They
    /// share the chunk size limits and streaming logic of rotating hero slots.
    #[allow(clippy::too_many_arguments)]
    pub fn build_layout(
        stock: Arc<VpkArchive>,
        heroes: &[HeroRootPaths],
        static_inline_files: &BTreeMap<String, Vec<u8>>,
        extra_vanilla_fallbacks: &HashMap<String, HashMap<String, String>>,
        num_generations: u8,
        verbose_reads: bool,
        vrf_preload_guard: bool,
        local_sound_slots: &BTreeMap<String, u32>,
    ) -> Result<Self> {
        let catalog = glamour_vrf::hero_catalog::HeroCatalog::from_stock_vpk(&stock).ok();
        Self::build_catalog_layout(stock, heroes, static_inline_files, extra_vanilla_fallbacks,
            num_generations, verbose_reads, vrf_preload_guard, local_sound_slots, catalog.as_ref())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build_catalog_layout(
        stock: Arc<VpkArchive>,
        heroes: &[HeroRootPaths],
        static_inline_files: &BTreeMap<String, Vec<u8>>,
        extra_vanilla_fallbacks: &HashMap<String, HashMap<String, String>>,
        num_generations: u8,
        verbose_reads: bool,
        vrf_preload_guard: bool,
        local_sound_slots: &BTreeMap<String, u32>,
        catalog: Option<&glamour_vrf::hero_catalog::HeroCatalog>,
    ) -> Result<Self> {
        if vrf_preload_guard && !local_sound_slots.is_empty() {
            return Err(Error::Layout("original audio requires zero preload".into()));
        }
        let mut dir_specs = Vec::new();
        let mut inline_data = Vec::new();
        let mut static_inline_norm: HashSet<String> =
            HashSet::with_capacity(static_inline_files.len());
        let preload_len_u16: u16 = if vrf_preload_guard { 1 } else { 0 };

        for (raw_path, bytes) in static_inline_files {
            let norm = normalize_path(raw_path);
            if norm.is_empty() {
                return Err(Error::Layout("static inline file path cannot be empty".into()));
            }
            if !static_inline_norm.insert(norm.clone()) {
                return Err(Error::Layout(format!(
                    "duplicate normalized static inline file '{norm}'"
                )));
            }
            let entry_offset = u32::try_from(inline_data.len())
                .map_err(|_| Error::Layout("inline static data exceeded 4 GiB".into()))?;
            let entry_length = u32::try_from(bytes.len())
                .map_err(|_| Error::Layout(format!("static file '{norm}' exceeds 4 GiB")))?;
            dir_specs.push(VpkDirSpec {
                path: norm,
                crc32: crc32(bytes),
                archive_index: VPK_INLINE_ARCHIVE,
                entry_offset,
                entry_length,
            });
            inline_data.extend_from_slice(bytes);
        }

        let mut norm_extra_fallbacks: HashMap<String, HashMap<String, String>> =
            HashMap::with_capacity(extra_vanilla_fallbacks.len());
        for (raw_slug, map) in extra_vanilla_fallbacks {
            let slug = normalize_slug(raw_slug);
            let entry = norm_extra_fallbacks.entry(slug).or_default();
            for (slot_p, stock_p) in map {
                entry.insert(normalize_path(slot_p), normalize_path(stock_p));
            }
        }

        // Reserve the first archive for each hero up front so adding overflow archives
        // never changes another hero's root archive number.
        let mut chunks = heroes.iter().enumerate()
            .map(|(idx, hero)| HeroChunkLayout::new(normalize_slug(&hero.slug), idx + 1))
            .collect::<Result<Vec<_>>>()?;
        let mut chunks_by_hero = HashMap::with_capacity(heroes.len());
        let mut active_map = HashMap::with_capacity(heroes.len());
        let mut vo_soundevents_by_hero: HashMap<String, String> = HashMap::new();

        let local = HeroRootPaths {
            slug: LOCAL_AUDIO.into(),
            model_vmdl_c: None,
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        let local = (!local_sound_slots.is_empty()).then_some(&local);
        for (idx, hero) in heroes.iter().chain(local).enumerate() {
            let norm_slug = normalize_slug(&hero.slug);
            if norm_slug.is_empty() {
                return Err(Error::Layout("hero slug cannot be empty".into()));
            }
            if chunks_by_hero.contains_key(&norm_slug) {
                return Err(Error::Layout(format!(
                    "duplicate normalized hero slug '{norm_slug}'"
                )));
            }

            let mut chunk_idx = if idx == heroes.len() {
                let next = chunks.len();
                chunks.push(HeroChunkLayout::new(norm_slug.clone(), next + 1)?);
                next
            } else {
                idx
            };
            let mut indices = vec![chunk_idx];
            let mut vanilla_stock_paths = norm_extra_fallbacks
                .remove(&norm_slug)
                .unwrap_or_default();

            let mut push_slot =
                |path: String, length: u32, vanilla_stock_path: Option<String>| -> Result<()> {
                    let norm = normalize_path(&path);
                    let preload_len = preload_len_u16;
                    if length <= preload_len as u32 {
                        return Err(Error::Layout(format!(
                            "slot '{norm}' length {length} too small for preload {preload_len}"
                        )));
                    }
                    let chunk_len = length - preload_len as u32;
                    let aligned_len = align_up_u64(chunk_len as u64, CHUNK_ALIGN);
                    if aligned_len > i32::MAX as u64 {
                        return Err(Error::Layout(format!("slot '{norm}' exceeds 2 GiB")));
                    }
                    if chunks[chunk_idx].total_size + aligned_len > i32::MAX as u64 {
                        chunk_idx = chunks.len();
                        chunks.push(HeroChunkLayout::new(norm_slug.clone(), chunk_idx + 1)?);
                        indices.push(chunk_idx);
                    }
                    let chunk = &mut chunks[chunk_idx];
                    let offset = chunk.total_size;
                    dir_specs.push(VpkDirSpec {
                        path: norm.clone(),
                        crc32: 0,
                        archive_index: chunk.archive_index,
                        entry_offset: offset as u32,
                        entry_length: chunk_len,
                    });
                    chunk.slot_by_path.insert(norm.clone(), chunk.slots.len());
                    chunk.slots.push(VirtualSlot {
                        path: norm.clone(),
                        offset,
                        length: chunk_len,
                        preload_len,
                    });
                    if let Some(sp) = vanilla_stock_path.or_else(|| vanilla_stock_paths.remove(&norm)) {
                        chunk.vanilla_stock_paths.insert(norm, normalize_path(&sp));
                    }
                    chunk.total_size += aligned_len;
                    Ok(())
                };

            if norm_slug == LOCAL_AUDIO {
                for (path, &length) in local_sound_slots {
                    if !path.starts_with("sounds/") || !path.ends_with(".vsnd_c")
                        || !stock.entries.contains_key(path) || static_inline_norm.contains(path)
                    {
                        return Err(Error::Layout(format!("invalid local sound slot '{path}'")));
                    }
                    push_slot(path.clone(), length, Some(path.clone()))?;
                }
                chunks_by_hero.insert(norm_slug.clone(), indices);
                active_map.insert(norm_slug, Arc::new(HeroActiveState::vanilla()));
                continue;
            }

            if let Some(model_path) = &hero.model_vmdl_c {
                let norm = normalize_path(model_path);
                if !static_inline_norm.contains(&norm)
                    && let Some(entry) = stock.get(&norm)
                {
                    let vanilla_len = (entry.preload.len() + entry.entry_length as usize) as u32;
                    let slot_len = vanilla_len
                        .saturating_add(4 * 1024 * 1024)
                        .max(SLOT_ROOT_MODEL_MIN_SIZE);
                    push_slot(norm.clone(), slot_len, Some(norm))?;
                }
            }
            let accessories = accessory_roots(&stock, &norm_slug, catalog);
            if !accessories.is_empty() {
                for (path, length) in accessories {
                    push_slot(path.clone(), length, Some(path))?;
                }
                for generation in 0..num_generations.min(NUM_MODEL_ROTATING_GENS) {
                    for (path, length) in accessory_slots(&norm_slug, generation) {
                        push_slot(path, length, None)?;
                    }
                }
            }
            if let Some(se_path) = &hero.hero_soundevents_c {
                let norm = normalize_path(se_path);
                if !static_inline_norm.contains(&norm)
                    && let Some(entry) = stock.get(&norm)
                {
                    let vanilla_len = (entry.preload.len() + entry.entry_length as usize) as u32;
                    let slot_len = vanilla_len
                        .saturating_add(64 * 1024)
                        .max(SLOT_ROOT_SE_SIZE);
                    push_slot(norm.clone(), slot_len, Some(norm))?;
                }
            }
            if let Some(vo_path) = &hero.vo_soundevents_c {
                let norm = normalize_path(vo_path);
                vo_soundevents_by_hero.insert(norm_slug.clone(), norm.clone());
                if !static_inline_norm.contains(&norm)
                    && let Some(entry) = stock.get(&norm)
                {
                    let vanilla_len = (entry.preload.len() + entry.entry_length as usize) as u32;
                    let slot_len = vanilla_len
                        .saturating_add(64 * 1024)
                        .max(SLOT_ROOT_VO_SE_SIZE);
                    push_slot(norm.clone(), slot_len, Some(norm))?;
                }
            }

            // Keep the model tree and early SFX generations in the primary archive.
            // Large voice banks can span the remaining capacity and a second archive.
            let mut voice_slots = Vec::new();
            for gen_idx in 0..num_generations {
                for (path, len) in hero_generation_slots(&norm_slug, gen_idx) {
                    if extract_vo_slot_gen(&path).is_some() {
                        voice_slots.push((path, len));
                    } else {
                        push_slot(path, len, None)?;
                    }
                }
            }
            for (path, len) in voice_slots {
                push_slot(path, len, None)?;
            }
            chunks_by_hero.insert(norm_slug.clone(), indices);
            active_map.insert(norm_slug, Arc::new(HeroActiveState::vanilla()));
        }

        let external_preload: &[u8] = if vrf_preload_guard { &[0x00] } else { &[] };
        let dir_vpk_bytes = Arc::new(build_vpk_v2_dir_with_external_preload(
            &dir_specs,
            &inline_data,
            external_preload,
        )?);
        let now_secs = unix_now_secs();
        Ok(Self {
            dir_vpk_bytes,
            chunks,
            chunks_by_hero,
            vrf_preload_guard,
            stock,
            active: RwLock::new(active_map),
            vanilla_cache: Mutex::new(PayloadLruCache::new(
                VANILLA_CACHE_MAX_BYTES,
                VANILLA_CACHE_MAX_ENTRIES,
            )),
            sound_reads: Arc::default(),
            model_reads: RwLock::default(),
            model_files: RwLock::default(),
            sound_sources: Mutex::default(),
            stock_handles: Mutex::default(),
            peer_sources: RwLock::default(),
            sync_gates: Mutex::new(SyncGateState::default()),
            sync_cv: Condvar::new(),
            next_sync_token: AtomicU64::new(0),
            active_sync_count: AtomicUsize::new(0),
            visual_reads_since_reset: RwLock::new(VisualReads::default()),
            audio_reads_since_reset: RwLock::new(HashSet::new()),
            on_hero_visual_read: RwLock::new(None),
            state_version: AtomicU64::new(1),
            created_unix_secs: now_secs,
            last_modified_secs: AtomicU64::new(now_secs),
            vo_soundevents_by_hero,
            dynamic_vanilla_fallbacks: RwLock::new(HashMap::new()),
            read_log: RwLock::new(Vec::new()),
            verbose_reads,
        })
    }

    /// Returns `true` if hero chunk entries emit `preload_bytes = 1` (`[0x00]`) to prevent
    /// Source 2 `CPackedStore::MapFile` from creating stale `MapViewOfFile` mappings on Windows.
    pub fn has_vrf_preload_guard(&self) -> bool {
        self.vrf_preload_guard
    }

    /// Monotonic counter incremented on every hero state mutation (for HTTP ETag / cache busting).
    pub fn state_version(&self) -> u64 {
        self.state_version.load(Ordering::Acquire)
    }

    /// Creation Unix timestamp (UTC seconds) of this virtual VPK bank.
    pub fn created_unix_secs(&self) -> u64 {
        self.created_unix_secs
    }

    /// Strictly non-decreasing last-modified Unix timestamp (UTC seconds), bumped on every mutation.
    pub fn last_modified_unix_secs(&self) -> u64 {
        self.last_modified_secs.load(Ordering::Acquire)
    }

    fn bump_state_version(&self) {
        self.state_version.fetch_add(1, Ordering::AcqRel);
        let now = unix_now_secs();
        loop {
            let prev = self.last_modified_secs.load(Ordering::Acquire);
            let next = now.max(prev.saturating_add(1));
            if self
                .last_modified_secs
                .compare_exchange_weak(prev, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                break;
            }
        }
    }

    /// Fast non-blocking check indicating whether `chunk_idx` currently has an active unexpired
    /// `HeroSyncGate` or match handshake gate that would block `read_chunk`. Lock-free in the
    /// common case when no hero or handshake is syncing.
    pub fn is_chunk_syncing(&self, chunk_idx: usize) -> bool {
        if self.active_sync_count.load(Ordering::Acquire) == 0 {
            return false;
        }
        let Some(chunk) = self.chunks.get(chunk_idx) else {
            return false;
        };
        let gates = lock_or_recover(&self.sync_gates);
        let now = Instant::now();
        if gates.handshake.as_ref().is_some_and(|h| now < h.deadline) {
            return true;
        }
        gates
            .heroes
            .get(&chunk.slug)
            .is_some_and(|g| !g.missed_window && now < g.deadline)
    }

    /// Fast non-blocking check indicating whether `slug` currently has an active unexpired sync gate.
    pub fn is_hero_syncing(&self, slug: &str) -> bool {
        if self.active_sync_count.load(Ordering::Acquire) == 0 {
            return false;
        }
        let norm = normalize_slug(slug);
        let gates = lock_or_recover(&self.sync_gates);
        gates
            .heroes
            .get(&norm)
            .is_some_and(|g| !g.missed_window && Instant::now() < g.deadline)
    }

    /// A model read is parked behind this download, before the first byte is served.
    pub fn has_waiting_visual_read(&self, slug: &str) -> bool {
        let gates = lock_or_recover(&self.sync_gates);
        gates.heroes.get(slug).is_some_and(|g| {
            g.visual_waiting && !g.missed_window && Instant::now() < g.deadline
        })
    }

    /// Arms a short bounded match-room handshake barrier on visual and sound-event roots until
    /// `deadline` or `release_match_handshake()`. Streaming clips and `pak01_dir.vpk` are never
    /// blocked by this barrier.
    pub fn begin_match_handshake(&self, deadline: Instant) -> u64 {
        let token = self.next_sync_token.fetch_add(1, Ordering::AcqRel) + 1;
        {
            let mut gates = lock_or_recover(&self.sync_gates);
            gates.handshake = Some(HandshakeGate { token, deadline });
            self.active_sync_count
                .store(gates.active_count(), Ordering::Release);
        }
        self.sync_cv.notify_all();
        token
    }

    /// Releases any active match-room handshake barrier immediately (typically right after
    /// per-hero `HeroSyncGate`s have been armed from incoming `room_state`).
    pub fn release_match_handshake(&self) {
        let changed = {
            let mut gates = lock_or_recover(&self.sync_gates);
            let had = gates.handshake.take().is_some();
            if had {
                self.active_sync_count
                    .store(gates.active_count(), Ordering::Release);
            }
            had
        };
        if changed {
            self.sync_cv.notify_all();
        }
    }

    /// Registers an optional non-blocking callback fired the first time Deadlock reads a hero's
    /// `.vmdl_c` since the last `reset_visual_read_tracker()` call (e.g. to trigger safe
    /// non-mounting background blob prefetching without blocking `read_chunk`).
    pub fn set_hero_visual_read_callback(&self, cb: Option<HeroVisualReadCallback>) {
        let mut guard = write_or_recover(&self.on_hero_visual_read);
        *guard = cb;
    }

    /// Release the match's model snapshots when returning to the hideout or ending a match.
    pub fn reset_visual_read_tracker(&self) {
        *write_or_recover(&self.visual_reads_since_reset) = VisualReads::default();
    }

    /// Source 2 reads the root and its dependencies in separate, sometimes concurrent,
    /// requests. Keep the first model's files together until the next map or rejoin.
    pub fn begin_match_visual_reads(&self) {
        *write_or_recover(&self.visual_reads_since_reset) = VisualReads {
            in_match: true,
            ..VisualReads::default()
        };
    }

    /// Finish the current dependency chain, then apply a changed local selection
    /// or a revoked peer skin on the next model open.
    pub fn refresh_model_on_next_read(&self, slug: &str) -> bool {
        let active = read_or_recover(&self.active);
        let mut reads = write_or_recover(&self.visual_reads_since_reset);
        let Some(Some(pinned)) = reads.heroes.get(slug) else {
            return false;
        };
        if let Some(current) = active.get(slug)
            && current.files.iter().filter(|(p, _)| is_visual_slot(p)).count() == pinned.files.len()
            && pinned.files.iter().all(|(p, bytes)| current.files.get(p) == Some(bytes))
        {
            return false;
        }
        reads.refresh_on_next_root.insert(slug.to_string());
        true
    }

    fn visual_snapshot(
        &self,
        slug: &str,
        state: &HeroActiveState,
        root: bool,
        material: bool,
    ) -> Option<Arc<HeroActiveState>> {
        {
            let reads = read_or_recover(&self.visual_reads_since_reset);
            if let Some(snapshot) = reads.heroes.get(slug)
                && !(root && reads.refresh_on_next_root.contains(slug))
            {
                return snapshot.clone();
            }
        }
        if !root && !material {
            return None;
        }
        let mut reads = write_or_recover(&self.visual_reads_since_reset);
        // A stock material can start a chain, but only a new model can retire one.
        let refresh = root && reads.refresh_on_next_root.remove(slug);
        if !refresh && let Some(snapshot) = reads.heroes.get(slug) {
            return snapshot.clone();
        }
        let snapshot = reads.in_match.then(|| {
            // Share payloads, but never retain a previous sound generation.
            let files = state.files.iter()
                .filter(|(path, _)| is_visual_slot(path))
                .map(|(path, bytes)| (path.clone(), Arc::clone(bytes)))
                .collect();
            Arc::new(HeroActiveState {
                visual_used: state.visual_used.clone(),
                label: state.label.clone(),
                model_gen: state.model_gen,
                files,
                ..HeroActiveState::vanilla()
            })
        });
        reads.heroes.insert(slug.to_string(), snapshot.clone());
        drop(reads);
        let cb = read_or_recover(&self.on_hero_visual_read).clone();
        if !refresh && let Some(cb) = cb {
            cb(slug);
        }
        snapshot
    }

    /// Returns `true` if Deadlock has already read `slug`'s root `.vmdl_c` since the last
    /// `reset_visual_read_tracker()` call.
    pub fn was_hero_visual_read(&self, slug: &str) -> bool {
        let norm = normalize_slug(slug);
        let reads = read_or_recover(&self.visual_reads_since_reset);
        reads.heroes.contains_key(&norm)
    }

    /// Resets the audio slot read tracker (called on match start, `sound_gen` rotation, return to
    /// hideout, and match end).
    pub fn reset_audio_read_tracker(&self) {
        let mut reads = write_or_recover(&self.audio_reads_since_reset);
        reads.clear();
    }

    /// Clears visual/audio read trackers and read log entries produced by startup mount probes
    /// (WinFsp / LoopbackWebDav `probe_dir_and_chunk_read`) before Deadlock begins reading.
    pub fn clear_probe_read_state(&self) {
        self.reset_visual_read_tracker();
        self.reset_audio_read_tracker();
        write_or_recover(&self.read_log).clear();
    }

    /// Returns `true` if Deadlock has already read any audio slot (`sounds/...`) for `slug`
    /// since the last `reset_audio_read_tracker()` call.
    pub fn was_hero_audio_read(&self, slug: &str) -> bool {
        let norm = normalize_slug(slug);
        let reads = read_or_recover(&self.audio_reads_since_reset);
        reads.contains(&norm)
    }

    /// Registers a bounded wait gate on `slug` until `deadline` (e.g. 3.5 s on match load).
    /// Model and soundevent reads wait until completion or the deadline. Audio streams bypass it.
    ///
    /// If an incomplete gate is already active for `slug` (deadline still in the future and not
    /// yet missed), its deadline is NOT extended (preventing starvation from repeated room_state
    /// broadcasts). Arming a new gate or replacing an expired one assigns a monotonic token and
    /// notifies waiting readers.
    pub fn begin_hero_sync(&self, slug: &str, deadline: Instant) {
        let norm = normalize_slug(slug);
        let now = Instant::now();
        {
            let mut gates = lock_or_recover(&self.sync_gates);
            if let Some(existing) = gates.heroes.get(&norm)
                && !existing.missed_window
                && now < existing.deadline
            {
                return;
            }
            let token = self.next_sync_token.fetch_add(1, Ordering::AcqRel) + 1;
            gates.heroes.insert(
                norm,
                HeroSyncGate {
                    token,
                    completion_token: token,
                    visual_waiting: false,
                    deadline,
                    missed_window: false,
                },
            );
            self.active_sync_count
                .store(gates.active_count(), Ordering::Release);
        }
        self.sync_cv.notify_all();
    }

    /// Transfer an in-progress download to a different publisher without releasing
    /// parked game reads, losing their priority, or extending their deadline.
    pub fn retarget_hero_sync(&self, slug: &str) {
        let mut gates = lock_or_recover(&self.sync_gates);
        if let Some(gate) = gates.heroes.get_mut(&normalize_slug(slug)) {
            gate.completion_token = self.next_sync_token.fetch_add(1, Ordering::AcqRel) + 1;
        }
    }

    /// Returns the active download's completion token, if a gate is registered.
    pub fn current_sync_token(&self, slug: &str) -> Option<u64> {
        if self.active_sync_count.load(Ordering::Acquire) == 0 {
            return None;
        }
        let norm = normalize_slug(slug);
        let gates = lock_or_recover(&self.sync_gates);
        gates.heroes.get(&norm).map(|g| g.completion_token)
    }

    /// Releases the wait gate on `slug` ONLY if its active token still matches `expected_token`,
    /// preventing stale background workers from prematurely releasing a newer match's sync gate.
    pub fn complete_hero_sync_if_token(&self, slug: &str, expected_token: u64) -> Option<bool> {
        let norm = normalize_slug(slug);
        let missed = {
            let mut gates = lock_or_recover(&self.sync_gates);
            let matches = gates
                .heroes
                .get(&norm)
                .is_some_and(|g| g.completion_token == expected_token);
            if !matches {
                return None;
            }
            let res = gates.heroes.remove(&norm).is_some_and(|g| g.missed_window);
            self.active_sync_count
                .store(gates.active_count(), Ordering::Release);
            res
        };
        self.sync_cv.notify_all();
        Some(missed)
    }

    /// Releases the wait gate on `slug` and returns whether Deadlock already timed out waiting for it.
    pub fn complete_hero_sync(&self, slug: &str) -> bool {
        let norm = normalize_slug(slug);
        let missed = {
            let mut gates = lock_or_recover(&self.sync_gates);
            let res = gates.heroes.remove(&norm).is_some_and(|g| g.missed_window);
            self.active_sync_count
                .store(gates.active_count(), Ordering::Release);
            res
        };
        self.sync_cv.notify_all();
        missed
    }

    /// Clears all pending per-hero sync gates and any active match-room handshake barrier.
    pub fn clear_all_sync_gates(&self) {
        {
            let mut gates = lock_or_recover(&self.sync_gates);
            gates.handshake = None;
            gates.heroes.clear();
            self.active_sync_count.store(0, Ordering::Release);
        }
        self.sync_cv.notify_all();
    }

    fn wait_if_syncing(&self, chunk: &HeroChunkLayout, offset: u64, size: usize) {
        if self.active_sync_count.load(Ordering::Acquire) == 0 {
            return;
        }
        let kind = chunk_read_kind(chunk, offset, size);
        if kind == ChunkReadKind::AudioStream {
            return;
        }
        let mut gates = lock_or_recover(&self.sync_gates);

        // Phase 1: Bounded match-room handshake barrier. Because `handshake`
        // and `heroes` share this mutex, releasing the handshake immediately after arming
        // per-hero `HeroSyncGate`s transitions straight into Phase 2 with zero gap.
        while let Some(hs) = gates.handshake.as_ref() {
            let now = Instant::now();
            if now >= hs.deadline {
                gates.handshake = None;
                self.active_sync_count
                    .store(gates.active_count(), Ordering::Release);
                break;
            }
            let expected_hs = hs.token;
            let remaining = hs.deadline - now;
            let (new_gates, wait_res) = self
                .sync_cv
                .wait_timeout(gates, remaining)
                .unwrap_or_else(|e| e.into_inner());
            gates = new_gates;
            if wait_res.timed_out() {
                if gates
                    .handshake
                    .as_ref()
                    .is_some_and(|h| h.token == expected_hs)
                {
                    gates.handshake = None;
                    self.active_sync_count
                        .store(gates.active_count(), Ordering::Release);
                }
                break;
            }
        }

        // Phase 2: Per-hero download gate.
        let slug = chunk.slug.as_str();
        let expected_token = match gates.heroes.get_mut(slug) {
            Some(gate) => {
                let now = Instant::now();
                if gate.missed_window || now >= gate.deadline {
                    gate.missed_window = true;
                    return;
                }
                gate.visual_waiting |= kind == ChunkReadKind::Visual;
                gate.token
            }
            None => return,
        };
        loop {
            let remaining = match gates.heroes.get_mut(slug) {
                Some(gate) if gate.token == expected_token => {
                    let now = Instant::now();
                    if gate.missed_window || now >= gate.deadline {
                        gate.missed_window = true;
                        return;
                    }
                    gate.deadline - now
                }
                _ => return,
            };
            let (new_gates, wait_res) = self
                .sync_cv
                .wait_timeout(gates, remaining)
                .unwrap_or_else(|e| e.into_inner());
            gates = new_gates;
            if wait_res.timed_out() {
                if let Some(g) = gates.heroes.get_mut(slug)
                    && g.token == expected_token
                {
                    g.missed_window = true;
                }
                return;
            }
        }
    }

    pub(crate) fn primary_chunks(&self) -> &[HeroChunkLayout] {
        let count = self.chunks_by_hero.len() - usize::from(self.chunks_by_hero.contains_key(LOCAL_AUDIO));
        &self.chunks[..count]
    }

    pub(crate) fn hero_chunks(&self, slug: &str) -> impl Iterator<Item = (usize, &HeroChunkLayout)> {
        self.chunks_by_hero.get(slug).into_iter().flatten().map(|&idx| (idx, &self.chunks[idx]))
    }

    /// Resolve an already normalized hero and path to the archive and slot declared in the VPK.
    pub fn locate_slot(&self, slug: &str, path: &str) -> Option<(usize, &VirtualSlot)> {
        self.hero_chunks(slug).find_map(|(idx, chunk)| {
            chunk.slot_by_path.get(path).map(|&slot| (idx, &chunk.slots[slot]))
        })
    }

    fn normalize_slot_payload(
        &self,
        norm_path: &str,
        slot: &VirtualSlot,
        bytes: Vec<u8>,
    ) -> Result<Vec<u8>> {
        let cap = slot.logical_capacity();
        if !self.vrf_preload_guard || slot.preload_len == 0 {
            if bytes.len() > cap {
                return Err(Error::Layout(format!(
                    "file '{norm_path}' ({} bytes) exceeds declared slot length {cap}",
                    bytes.len()
                )));
            }
            return Ok(bytes);
        }
        let aligned = align_vrf_file_size_256(&bytes).map_err(|e| {
            Error::Layout(format!(
                "file '{norm_path}' failed VRF 256-byte preload alignment: {e}"
            ))
        })?;
        if aligned.len() > cap {
            return Err(Error::Layout(format!(
                "file '{norm_path}' ({} aligned bytes) exceeds declared slot length {cap}",
                aligned.len()
            )));
        }
        Ok(aligned)
    }

    /// Publish the whole local selection at once. Only original stock sound paths
    /// are in this layout, so no archive supplied here can replace scripts or visuals.
    pub fn set_local_audio(&self, mut sources: HashMap<String, Arc<VpkArchive>>) {
        sources.retain(|path, archive| {
            let Some((_, slot)) = self.locate_slot(LOCAL_AUDIO, path) else {
                return false;
            };
            let fits = archive.entries.get(path).is_some_and(|entry| {
                let size = entry.preload.len() + entry.entry_length as usize;
                size > 0 && size <= slot.logical_capacity()
            });
            if !fits {
                // A larger clip found on rescan needs a new directory on restart.
                // Keep masking the addon in direct mounts in the meantime.
                *archive = Arc::clone(&self.stock);
            }
            true
        });
        let state = HeroActiveState {
            label: "local audio".into(),
            local_audio: sources,
            ..HeroActiveState::vanilla()
        };
        let mut guard = write_or_recover(&self.active);
        guard.insert(LOCAL_AUDIO.into(), Arc::new(state));
        self.bump_state_version();
    }

    pub(crate) fn materialize_local_audio(&self, files: &mut BTreeMap<String, Vec<u8>>) -> Result<()> {
        let Some(state) = read_or_recover(&self.active).get(LOCAL_AUDIO).cloned() else {
            return Ok(());
        };
        for (path, archive) in &state.local_audio {
            let bytes = match archive.read_entry(path) {
                Ok(bytes) if is_vrf_v12(&bytes) => bytes,
                _ => {
                    eprintln!("[glamour-audio] cannot read or parse {path} in {}, serving stock", archive.dir_path.display());
                    self.stock.read_entry(path)?
                }
            };
            files.insert(path.clone(), bytes);
        }
        Ok(())
    }

    pub fn set_hero_state(&self, slug: &str, mut state: HeroActiveState) -> Result<()> {
        let norm_slug = normalize_slug(slug);
        if !self.chunks_by_hero.contains_key(&norm_slug) {
            return Err(Error::Layout(format!("unknown hero slug '{slug}'")));
        }
        let mut normalized_files = HashMap::with_capacity(state.files.len());
        for (path, bytes) in state.files {
            let norm_path = normalize_path(&path);
            let (_, slot) = self.locate_slot(&norm_slug, &norm_path)
                .ok_or_else(|| {
                    Error::Layout(format!("path '{norm_path}' not in hero '{norm_slug}' layout"))
                })?;
            let prepared = if self.vrf_preload_guard && slot.preload_len > 0 {
                Arc::new(self.normalize_slot_payload(&norm_path, slot, (*bytes).clone())?)
            } else {
                let cap = slot.logical_capacity();
                if bytes.len() > cap {
                    return Err(Error::Layout(format!(
                        "file '{norm_path}' ({} bytes) exceeds declared slot length {cap}",
                        bytes.len()
                    )));
                }
                bytes
            };
            normalized_files.insert(norm_path, prepared);
        }
        state.files = normalized_files;
        {
            let mut guard = write_or_recover(&self.active);
            guard.insert(norm_slug, Arc::new(state));
            self.bump_state_version();
        }
        Ok(())
    }

    /// Merges additional files (e.g., a new visual or sound generation) into a hero's active state
    /// without wiping already-active visual or audio entries for other subsystems.
    pub fn merge_hero_files(
        &self,
        slug: &str,
        label: impl Into<String>,
        generation: u8,
        extra_files: BTreeMap<String, Vec<u8>>,
    ) -> Result<()> {
        let norm_slug = normalize_slug(slug);
        if !self.chunks_by_hero.contains_key(&norm_slug) {
            return Err(Error::Layout(format!("unknown hero slug '{slug}'")));
        }
        let mut norm_extra = Vec::with_capacity(extra_files.len());
        for (path, bytes) in extra_files {
            let norm = normalize_path(&path);
            let (_, slot) = self.locate_slot(&norm_slug, &norm)
                .ok_or_else(|| {
                    Error::Layout(format!("path '{norm}' not in hero '{norm_slug}' layout"))
                })?;
            let prepared = self.normalize_slot_payload(&norm, slot, bytes)?;
            norm_extra.push((norm, prepared));
        }

        let mut inferred_model: Option<u8> = None;
        let mut inferred_sfx: Option<u8> = None;
        let mut inferred_vo: Option<u8> = None;
        for (p, _) in &norm_extra {
            if let Some(g) = extract_model_slot_gen(p) {
                inferred_model = Some(inferred_model.map_or(g, |prev| prev.max(g)));
            } else if let Some(g) = extract_sfx_slot_gen(p) {
                inferred_sfx = Some(inferred_sfx.map_or(g, |prev| prev.max(g)));
            } else if let Some(g) = extract_vo_slot_gen(p) {
                inferred_vo = Some(inferred_vo.map_or(g, |prev| prev.max(g)));
            }
        }

        {
            let mut guard = write_or_recover(&self.active);
            let entry_arc = guard
                .entry(norm_slug)
                .or_insert_with(|| Arc::new(HeroActiveState::vanilla()));
            let entry = Arc::make_mut(entry_arc);
            entry.label = label.into();
            entry.generation = generation;
            if let Some(g) = inferred_model {
                entry.model_gen = g;
            }
            if let Some(g) = inferred_sfx {
                entry.sfx_gen = g;
            }
            if let Some(g) = inferred_vo {
                entry.vo_gen = g;
            }
            for (k, v) in norm_extra {
                entry.files.insert(k, Arc::new(v));
            }
            self.bump_state_version();
        }
        Ok(())
    }

    /// Atomically replaces a hero's SFX files for `sound_gen` (pruning all stale previous SFX
    /// generations `sounds/glamour/<slug>/r*/sfx_*` and non-VO hero `.vsndevts_c` so RAM does not
    /// leak across rotations) while preserving all currently mounted visual files (`.vmdl_c`,
    /// `.vmesh_c`, `.vmat_c`, `.vtex_c`) AND preserving active VO files (`vo_*` and VO
    /// `.vsndevts_c`) unless new VO files are explicitly supplied in `audio_files`.
    pub fn replace_hero_audio_gen(
        &self,
        slug: &str,
        label: impl Into<String>,
        sound_gen: u8,
        audio_files: BTreeMap<String, Vec<u8>>,
    ) -> Result<()> {
        self.replace_hero_audio_inner(slug, label, sound_gen, audio_files, false)
    }

    /// Atomically replaces a hero's entire audio layer (both SFX and VO) for `sound_gen` while
    /// preserving all currently mounted visual files (`.vmdl_c`, `.vmesh_c`, `.vmat_c`, `.vtex_c`).
    /// Used when swapping a hero's Audio slot or mounting a peer audio layer so stale VO overrides
    /// from a previous mod never bleed into an SFX-only replacement.
    pub fn replace_hero_audio_layer(
        &self,
        slug: &str,
        label: impl Into<String>,
        sound_gen: u8,
        audio_files: BTreeMap<String, Vec<u8>>,
    ) -> Result<()> {
        self.replace_hero_audio_inner(slug, label, sound_gen, audio_files, true)
    }

    fn replace_hero_audio_inner(
        &self,
        slug: &str,
        label: impl Into<String>,
        sound_gen: u8,
        audio_files: BTreeMap<String, Vec<u8>>,
        clear_unreplaced_vo: bool,
    ) -> Result<()> {
        let norm_slug = normalize_slug(slug);
        if !self.chunks_by_hero.contains_key(&norm_slug) {
            return Err(Error::Layout(format!("unknown hero slug '{slug}'")));
        }
        let mut norm_audio = Vec::with_capacity(audio_files.len());
        for (path, bytes) in audio_files {
            let norm = normalize_path(&path);
            let (_, slot) = self.locate_slot(&norm_slug, &norm)
                .ok_or_else(|| {
                    Error::Layout(format!("path '{norm}' not in hero '{norm_slug}' layout"))
                })?;
            let prepared = self.normalize_slot_payload(&norm, slot, bytes)?;
            norm_audio.push((norm, prepared));
        }

        let vo_se_path = self.vo_soundevents_by_hero.get(&norm_slug).map(String::as_str);
        let mut supplies_sfx = false;
        let mut supplies_vo = false;
        let mut inferred_sfx_gen: Option<u8> = None;
        let mut inferred_vo_gen: Option<u8> = None;
        for (p, _) in &norm_audio {
            if let Some(g) = extract_sfx_slot_gen(p) {
                supplies_sfx = true;
                inferred_sfx_gen = Some(inferred_sfx_gen.map_or(g, |prev| prev.max(g)));
            } else if let Some(g) = extract_vo_slot_gen(p) {
                supplies_vo = true;
                inferred_vo_gen = Some(inferred_vo_gen.map_or(g, |prev| prev.max(g)));
            } else if is_vo_soundevent_path(p, vo_se_path) {
                supplies_vo = true;
            } else if p.ends_with(".vsndevts_c") {
                supplies_sfx = true;
            }
        }
        // When `clear_unreplaced_vo` is true (full audio-slot replacement) or `audio_files` is
        // empty (explicit vanilla audio revert / failed audio CDR), clear both SFX and VO
        // overrides so stale VO slots never bleed across swaps.
        let clear_vo = clear_unreplaced_vo || supplies_vo || norm_audio.is_empty();

        {
            let mut guard = write_or_recover(&self.active);
            let entry_arc = guard
                .entry(norm_slug.clone())
                .or_insert_with(|| Arc::new(HeroActiveState::vanilla()));
            let entry = Arc::make_mut(entry_arc);
            entry.audio_used = Arc::default();
            entry.files.retain(|path, _| {
                if is_hero_sfx_slot_path(path, &norm_slug) {
                    return false;
                }
                if is_hero_vo_slot_path(path, &norm_slug) {
                    return !clear_vo;
                }
                if path.ends_with(".vsndevts_c") {
                    if is_vo_soundevent_path(path, vo_se_path) {
                        return !clear_vo;
                    }
                    return false;
                }
                true
            });
            for (k, v) in norm_audio {
                entry.files.insert(k, Arc::new(v));
            }
            if supplies_sfx || !supplies_vo {
                entry.sfx_gen = inferred_sfx_gen.unwrap_or(sound_gen % NUM_SFX_ROTATING_GENS);
            }
            if clear_vo {
                entry.vo_gen = inferred_vo_gen.unwrap_or(sound_gen % NUM_VO_ROTATING_GENS);
            }
            entry.generation = sound_gen;
            entry.label = if entry.files.is_empty() {
                "vanilla".into()
            } else {
                label.into()
            };
            self.bump_state_version();
        }
        Ok(())
    }

    /// Returns true if `slug` currently has an active modded override mounted at `path`.
    pub fn has_active_file(&self, slug: &str, path: &str) -> bool {
        let norm_slug = normalize_slug(slug);
        let norm = normalize_path(path);
        let guard = read_or_recover(&self.active);
        guard
            .get(&norm_slug)
            .is_some_and(|st| st.files.contains_key(&norm))
    }

    /// Returns a snapshot of `(active_generation, active_files)` for `slug` when any modded
    /// overrides are mounted, or `None` when `slug` is pure vanilla.
    pub fn active_hero_files(&self, slug: &str) -> Option<(u8, BTreeMap<String, Vec<u8>>)> {
        let norm_slug = normalize_slug(slug);
        let guard = read_or_recover(&self.active);
        let st = guard.get(&norm_slug)?;
        if st.files.is_empty() {
            return None;
        }
        let files = st
            .files
            .iter()
            .map(|(k, v)| (k.clone(), (**v).clone()))
            .collect();
        Some((st.generation, files))
    }

    /// Returns a full cloned `HeroActiveState` (including independent `model_gen`, `sfx_gen`,
    /// `vo_gen`) when `slug` has any active overrides, or `None` when pure vanilla.
    pub fn active_hero_state(&self, slug: &str) -> Option<HeroActiveState> {
        let norm_slug = normalize_slug(slug);
        let guard = read_or_recover(&self.active);
        let st = guard.get(&norm_slug)?;
        if st.files.is_empty() {
            return None;
        }
        Some((**st).clone())
    }

    pub(crate) fn vo_soundevent_path(&self, slug: &str) -> Option<&str> {
        self.vo_soundevents_by_hero.get(slug).map(String::as_str)
    }

    pub(crate) fn has_vanilla_fallback(&self, chunk: &HeroChunkLayout, slot_path: &str) -> bool {
        if chunk.vanilla_stock_paths.contains_key(slot_path) {
            return true;
        }
        let guard = read_or_recover(&self.dynamic_vanilla_fallbacks);
        guard
            .get(&chunk.slug)
            .is_some_and(|m| m.contains_key(slot_path))
    }

    pub fn active_status(&self) -> Vec<(String, String, u8, usize)> {
        let guard = read_or_recover(&self.active);
        self.primary_chunks()
            .iter()
            .map(|c| {
                let st = guard.get(&c.slug);
                match st {
                    Some(s) => (c.slug.clone(), s.label.clone(), s.generation, s.files.len()),
                    None => (c.slug.clone(), "vanilla".into(), 0, 0),
                }
            })
            .collect()
    }

    pub fn recent_reads(&self, max: usize) -> Vec<ReadLogEntry> {
        let guard = read_or_recover(&self.read_log);
        let start = guard.len().saturating_sub(max);
        guard[start..].to_vec()
    }

    /// Registers lazy stock vanilla fallback mappings (`slot_path_c -> stock_vpk_path_c`) for a
    /// hero at runtime (e.g. VO slots allocated by `remap_hero_mod`). If the hero later reverts
    /// to vanilla or swaps to a non-VO audio mod mid-match while Deadlock still caches the hero's
    /// VO `.vsndevts_c`, reads to those VO slots serve stock vanilla audio instead of zero bytes.
    pub fn register_vanilla_fallbacks(
        &self,
        slug: &str,
        fallbacks: &BTreeMap<String, String>,
    ) {
        if fallbacks.is_empty() {
            return;
        }
        let norm_slug = normalize_slug(slug);
        let mut guard = write_or_recover(&self.dynamic_vanilla_fallbacks);
        let entry = guard.entry(norm_slug).or_default();
        for (slot_p, stock_p) in fallbacks {
            entry.insert(normalize_path(slot_p), normalize_path(stock_p));
        }
    }

    pub fn model_generation_read(&self, slug: &str, generation: u8) -> bool {
        read_or_recover(&self.model_reads).contains(&(slug.to_owned(), generation))
    }

    pub fn effect_generation_read(&self, slug: &str, generation: u8) -> bool {
        read_or_recover(&self.sound_reads).effects.contains(&(slug.to_owned(), generation))
    }

    pub fn audio_restart_pending(&self, generation: u8) -> bool {
        let reads = read_or_recover(&self.sound_reads);
        let active = read_or_recover(&self.active);
        reads.paths.iter().any(|(path, pinned)| {
            if extract_sfx_slot_gen(path).is_some_and(|g| g != generation)
                || extract_vo_slot_gen(path).is_some_and(|g| g != 0)
            {
                return false;
            }
            let slug = &reads.owners[path];
            let Some(state) = active.get(slug) else { return false };
            if slug == LOCAL_AUDIO {
                let wanted = state.local_audio.get(path).unwrap_or(&self.stock);
                return match pinned {
                    SoundRead::Stock(_) => !Arc::ptr_eq(wanted, &self.stock),
                    SoundRead::Archive(source, _) => !Arc::ptr_eq(wanted, &source.archive)
                        && wanted.entries.get(path).map(|e| (e.crc32, e.entry_length))
                        != source.archive.entries.get(path).map(|e| (e.crc32, e.entry_length)),
                    SoundRead::Bytes(_) | SoundRead::Rebuilt(..) => true,
                };
            }
            let Some((idx, _)) = self.locate_slot(slug, path) else { return false };
            let stable = self.chunks[idx].vanilla_stock_paths.contains_key(path);
            let current = state.slot_payload(path, stable);
            match pinned {
                SoundRead::Stock(_) => current.is_some(),
                SoundRead::Bytes(b) => *b != current,
                SoundRead::Rebuilt(_, _, weak, checksum) => current.is_none_or(|bytes| {
                    weak.as_ptr() != Arc::as_ptr(&bytes) && *checksum != crc32(&bytes)
                }),
                SoundRead::Archive(source, key) => current.is_none_or(|bytes| {
                    source.archive.entries.get(key).is_none_or(|e| e.crc32 != crc32(&bytes))
                }),
            }
        })
    }

    pub fn register_peer_audio_source(&self, slug: &str, reader: PeerSoundReader) {
        write_or_recover(&self.peer_sources).insert(slug.into(), reader);
    }

    fn sound_source(&self, archive: &Arc<VpkArchive>) -> Arc<SoundSource> {
        let mut sources = lock_or_recover(&self.sound_sources);
        let entry = sources.entry(Arc::as_ptr(archive) as usize).or_default();
        if let Some(source) = entry.upgrade() {
            return source;
        }
        let source = Arc::new(SoundSource { archive: archive.clone(), handles: Mutex::default() });
        *entry = Arc::downgrade(&source);
        source
    }

    // Header and tail requests can use different handles and arrive in either order.
    // Pin the first result, including an empty slot, across layer and generation changes.
    fn read_sound(
        &self,
        reads: &SoundReads,
        chunk: &HeroChunkLayout,
        state: &HeroActiveState,
        path: &str,
    ) -> Option<Arc<Vec<u8>>> {
        let previous = read_or_recover(reads).paths.get(path).cloned();
        let pinned = previous.unwrap_or_else(|| {
            let stock = chunk.vanilla_stock_paths.get(path);
            let original = stock.cloned().or_else(|| {
                read_or_recover(&self.dynamic_vanilla_fallbacks).get(&chunk.slug)?.get(path).cloned()
            });
            let selected = if let Some(archive) = state.local_audio.get(path)
                && !Arc::ptr_eq(archive, &self.stock)
            {
                let source = self.sound_source(archive);
                if source.read(path).is_some_and(|b| is_vrf_v12(&b)) {
                    SoundRead::Archive(source, path.into())
                } else {
                    eprintln!("[glamour-audio] cannot read or parse {path} in {}, serving stock", archive.dir_path.display());
                    SoundRead::Stock(path.into())
                }
            } else if let Some(bytes) = state.slot_payload(path, stock.is_some()) {
                // Only reuse archive bytes that exactly match the validated mounted payload.
                let source = original.as_ref().and_then(|key| {
                    let local = read_or_recover(&self.active).get(LOCAL_AUDIO).and_then(|s| s.local_audio.get(key)).cloned();
                    if let Some(archive) = local {
                        let source = self.sound_source(&archive);
                        if source.read(key).as_ref() == Some(&bytes) {
                            return Some(SoundRead::Archive(source, key.clone()));
                        }
                    }
                    let reader = read_or_recover(&self.peer_sources).get(&chunk.slug).cloned()?;
                    (reader(key, path).as_ref() == Some(&*bytes)).then(|| {
                        SoundRead::Rebuilt(reader, key.clone(), Arc::downgrade(&bytes), crc32(&bytes))
                    })
                });
                source.unwrap_or(SoundRead::Bytes(Some(bytes)))
            } else if let Some(stock) = stock {
                SoundRead::Stock(stock.clone())
            } else if let Some(key) = &original
                && !extract_vo_slot_gen(path).is_some_and(|g| g != state.vo_gen)
            {
                SoundRead::Stock(key.clone())
            } else {
                SoundRead::Bytes(self.resolve_slot_payload(chunk, state, path))
            };
            let mut sounds = write_or_recover(reads);
            if let Some(g) = extract_sfx_slot_gen(path) {
                sounds.effects.insert((chunk.slug.clone(), g));
            }
            sounds.owners.insert(path.into(), chunk.slug.clone());
            let LaunchSounds { paths, pinned_bytes, .. } = &mut *sounds;
            paths.entry(path.to_owned()).or_insert_with(|| {
                if let SoundRead::Bytes(Some(bytes)) = &selected {
                    // Choose the original source before serving any bytes. Never
                    // evict a header whose streaming tail may still be requested.
                    if bytes.len() > SOUND_PIN_MAX_BYTES - *pinned_bytes {
                        return original.map_or(SoundRead::Bytes(None), SoundRead::Stock);
                    }
                    *pinned_bytes += bytes.len();
                }
                selected
            }).clone()
        });
        match pinned {
            SoundRead::Archive(source, key) => source.read(&key),
            SoundRead::Rebuilt(reader, key, weak, checksum) => weak.upgrade().or_else(|| {
                reader(&key, path).filter(|bytes| crc32(bytes) == checksum).map(Arc::new)
            }),
            SoundRead::Stock(stock) => self.load_vanilla_lazy(&stock),
            SoundRead::Bytes(bytes) => bytes,
        }
    }

    fn resolve_slot_payload(
        &self,
        chunk: &HeroChunkLayout,
        state: &HeroActiveState,
        slot_path: &str,
    ) -> Option<Arc<Vec<u8>>> {
        if chunk.slug == LOCAL_AUDIO
            && let Some(source) = state.local_audio.get(slot_path)
            && !Arc::ptr_eq(source, &self.stock)
            && let Ok(bytes) = source.read_entry(slot_path)
            && is_vrf_v12(&bytes)
        {
            return Some(Arc::new(bytes));
        }
        let stock_path = chunk.vanilla_stock_paths.get(slot_path);
        if let Some(bytes) = state.slot_payload(slot_path, stock_path.is_some()) {
            return Some(bytes);
        }
        if let Some(sp) = stock_path {
            return self.load_vanilla_lazy(sp);
        }
        let dyn_stock_path = {
            let guard = read_or_recover(&self.dynamic_vanilla_fallbacks);
            let mappings = guard.get(&chunk.slug)?;
            let stock_path = mappings.get(slot_path)?;
            // A cached VO event can outlive a global sound rotation. VO slot
            // numbers vary by pack, so require the same hero and stock cue.
            if extract_vo_slot_gen(slot_path).is_some_and(|gen_idx| gen_idx != state.vo_gen)
                && let Some((_, cue)) = slot_path.rsplit_once('/')
            {
                let current = format!("sounds/glamour/{}/r{}/{cue}", chunk.slug, state.vo_gen);
                if mappings.get(&current) == Some(stock_path)
                    && let Some(bytes) = state.files.get(&current)
                {
                    return Some(Arc::clone(bytes));
                }
            }
            stock_path.clone()
        };
        self.load_vanilla_lazy(&dyn_stock_path)
    }

    /// Directly resolves the exact unpadded payload bytes for `(chunk_idx, slot_path)` from either
    /// active overrides or lazy vanilla stock fallback WITHOUT touching `read_log` and WITHOUT
    /// waiting on `HeroSyncGate`.
    pub fn read_slot_exact_bytes(&self, chunk_idx: usize, slot_path: &str) -> Option<Arc<Vec<u8>>> {
        let chunk = self.chunks.get(chunk_idx)?;
        let norm = normalize_path(slot_path);
        let slot = chunk
            .slot_by_path
            .get(&norm)
            .and_then(|&idx| chunk.slots.get(idx))?;
        if slot.length == 0 {
            return None;
        }
        let state = read_or_recover(&self.active).get(&chunk.slug).cloned()?;
        let payload = self.resolve_slot_payload(chunk, &state, &norm)?;
        if payload.is_empty() {
            return None;
        }
        let cap = slot.logical_capacity();
        if payload.len() > cap {
            Some(Arc::new(payload[..cap].to_vec()))
        } else {
            Some(payload)
        }
    }

    fn load_vanilla_lazy(&self, stock_path_c: &str) -> Option<Arc<Vec<u8>>> {
        {
            let mut cache = lock_or_recover(&self.vanilla_cache);
            if let Some(hit) = cache.get(stock_path_c) {
                return Some(hit);
            }
        }
        let raw_bytes = self.stock.read_entry_cached(stock_path_c, &mut lock_or_recover(&self.stock_handles)).ok()?;
        let bytes = if self.vrf_preload_guard {
            align_vrf_file_size_256(&raw_bytes).ok()?
        } else {
            raw_bytes
        };
        let arc = Arc::new(bytes);
        {
            let mut cache = lock_or_recover(&self.vanilla_cache);
            cache.insert(stock_path_c.to_string(), Arc::clone(&arc));
        }
        Some(arc)
    }

    #[cfg(test)]
    pub(crate) fn set_vanilla_cache_budget(&self, max_bytes: usize, max_entries: usize) {
        let mut cache = lock_or_recover(&self.vanilla_cache);
        cache.max_bytes = max_bytes;
        cache.max_entries = max_entries;
        while !cache.entries.is_empty()
            && (cache.total_bytes > cache.max_bytes || cache.entries.len() > cache.max_entries)
        {
            if !cache.evict_one() {
                break;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn vanilla_cache_stats(&self) -> (usize, usize) {
        let cache = lock_or_recover(&self.vanilla_cache);
        (cache.entries.len(), cache.total_bytes)
    }

    /// Reads exact bytes `[offset .. min(offset + size, total_size))` from virtual chunk `chunk_idx`.
    /// Waits up to the hero's sync deadline if a peer download is in progress, then serves exact
    /// zero-padded `EntryLength` bytes (never returning a short read).
    /// Returns an empty `Vec` if `chunk_idx` is out of bounds or `offset >= total_size`.
    pub fn read_chunk(&self, chunk_idx: usize, offset: u64, size: usize) -> Vec<u8> {
        let Some(chunk) = self.chunks.get(chunk_idx) else {
            return Vec::new();
        };
        if offset >= chunk.total_size || size == 0 {
            return Vec::new();
        }
        self.wait_if_syncing(chunk, offset, size);

        let to_read = (chunk.total_size - offset)
            .min(size as u64)
            .min(MAX_SINGLE_READ_BYTES as u64) as usize;
        let mut out = vec![0u8; to_read];
        self.fill_chunk_slice(chunk, offset, &mut out);
        out
    }

    /// Reads up to `max_len` logical bytes of `slot` in `chunk_idx` using exact VPK v2
    /// `CPackedStore::ReadData` semantics: prepends any `pak01_dir.vpk` preload byte(s)
    /// (`[0x00]` when `vrf_preload_guard` is enabled) and reads the remaining bytes via
    /// `read_chunk(chunk_idx, slot.offset, ...)`.
    pub fn read_logical_slot(&self, chunk_idx: usize, slot: &VirtualSlot, max_len: usize) -> Vec<u8> {
        let want = max_len.min(slot.logical_capacity());
        if want == 0 {
            return Vec::new();
        }
        let pre = (slot.preload_len as usize).min(want);
        let mut out = Vec::with_capacity(want);
        out.resize(pre, 0u8);
        let rem = want - pre;
        if rem > 0 {
            let chunk_bytes = self.read_chunk(chunk_idx, slot.offset, rem);
            out.extend_from_slice(&chunk_bytes);
        }
        out
    }

    /// Reads exact bytes from virtual chunk `chunk_idx` at `offset` directly into `dst` without
    /// intermediate heap allocation or 64 MiB truncation. Returns the exact byte count filled
    /// (`0` if `chunk_idx` is out of bounds, `offset >= total_size`, or `dst.is_empty()`).
    pub fn read_chunk_into(&self, chunk_idx: usize, offset: u64, dst: &mut [u8]) -> usize {
        let Some(chunk) = self.chunks.get(chunk_idx) else {
            return 0;
        };
        if offset >= chunk.total_size || dst.is_empty() {
            return 0;
        }
        self.wait_if_syncing(chunk, offset, dst.len());
        let to_read = (chunk.total_size - offset).min(dst.len() as u64) as usize;
        let target = &mut dst[..to_read];
        target.fill(0);
        self.fill_chunk_slice(chunk, offset, target);
        to_read
    }

    /// Non-blocking variant for single-threaded event loops (such as Linux FUSE3): checks
    /// the match handshake barrier and `HeroSyncGate` and returns `None` immediately if the read
    /// must wait (so the caller can dispatch to a background worker without stalling the event loop).
    pub fn try_read_chunk_nonblocking(
        &self,
        chunk_idx: usize,
        offset: u64,
        size: usize,
    ) -> Option<Vec<u8>> {
        let Some(chunk) = self.chunks.get(chunk_idx) else {
            return Some(Vec::new());
        };
        if offset >= chunk.total_size || size == 0 {
            return Some(Vec::new());
        }
        if self.active_sync_count.load(Ordering::Acquire) != 0
            && let kind = chunk_read_kind(chunk, offset, size)
            && kind != ChunkReadKind::AudioStream
        {
            let mut gates = lock_or_recover(&self.sync_gates);
            let now = Instant::now();
            if let Some(hs) = gates.handshake.as_ref() {
                if now < hs.deadline {
                    return None;
                }
                gates.handshake = None;
                self.active_sync_count
                    .store(gates.active_count(), Ordering::Release);
            }
            if let Some(gate) = gates.heroes.get_mut(&chunk.slug) {
                if !gate.missed_window && now < gate.deadline {
                    gate.visual_waiting |= kind == ChunkReadKind::Visual;
                    return None;
                }
                gate.missed_window = true;
            }
        }
        let to_read = (chunk.total_size - offset)
            .min(size as u64)
            .min(MAX_SINGLE_READ_BYTES as u64) as usize;
        let mut out = vec![0u8; to_read];
        self.fill_chunk_slice(chunk, offset, &mut out);
        Some(out)
    }

    /// Waits on `HeroSyncGate` / match handshake for `[offset..offset+size)` on `chunk_idx`,
    /// then returns a consistent `(HeroActiveState, state_version, last_modified_unix_secs)` tuple
    /// so HTTP/WebDAV callers emit post-swap `ETag`/`Last-Modified` headers and serve multi-slice
    /// responses from a single non-torn hero state snapshot.
    pub(crate) fn begin_chunk_stream_read(
        &self,
        chunk_idx: usize,
        offset: u64,
        size: u64,
    ) -> Option<(Arc<HeroActiveState>, u64, u64)> {
        let chunk = self.chunks.get(chunk_idx)?;
        if offset < chunk.total_size && size > 0 {
            let clamped = (chunk.total_size - offset)
                .min(size)
                .min(usize::MAX as u64) as usize;
            self.wait_if_syncing(chunk, offset, clamped);
        }
        let guard = read_or_recover(&self.active);
        let state = guard
            .get(&chunk.slug)
            .map(Arc::clone)
            .unwrap_or_else(|| Arc::new(HeroActiveState::vanilla()));
        Some((state, self.state_version(), self.last_modified_unix_secs()))
    }

    /// Reads exact bytes from `chunk_idx` using a previously captured `HeroActiveState` snapshot.
    pub(crate) fn read_chunk_from_snapshot(
        &self,
        chunk_idx: usize,
        state: &HeroActiveState,
        offset: u64,
        size: usize,
    ) -> Vec<u8> {
        let Some(chunk) = self.chunks.get(chunk_idx) else {
            return Vec::new();
        };
        if offset >= chunk.total_size || size == 0 {
            return Vec::new();
        }
        let to_read = (chunk.total_size - offset)
            .min(size as u64)
            .min(MAX_SINGLE_READ_BYTES as u64) as usize;
        let mut out = vec![0u8; to_read];
        self.fill_chunk_slice_with_state(chunk, state, offset, &mut out);
        out
    }

    fn fill_chunk_slice(&self, chunk: &HeroChunkLayout, offset: u64, out: &mut [u8]) {
        let state: Arc<HeroActiveState> = {
            let guard = read_or_recover(&self.active);
            guard
                .get(&chunk.slug)
                .map(Arc::clone)
                .unwrap_or_else(|| Arc::new(HeroActiveState::vanilla()))
        };
        self.fill_chunk_slice_with_state(chunk, &state, offset, out);
    }

    fn fill_chunk_slice_with_state(
        &self,
        chunk: &HeroChunkLayout,
        state: &HeroActiveState,
        offset: u64,
        out: &mut [u8],
    ) {
        let to_read = out.len();

        let mut cur_off = offset;
        let end_off = offset.saturating_add(to_read as u64);
        let mut idx = chunk
            .slots
            .partition_point(|s| s.offset.saturating_add(s.length as u64) <= cur_off);

        while idx < chunk.slots.len() && cur_off < end_off {
            let slot = &chunk.slots[idx];
            let slot_end = slot.offset.saturating_add(slot.length as u64);
            if slot.offset >= end_off {
                break;
            }
            if cur_off < slot.offset {
                cur_off = slot.offset.min(end_off);
                continue;
            }

            let overlap_start = cur_off;
            let overlap_end = end_off.min(slot_end);
            let slot_rel = (overlap_start - slot.offset) as usize;
            let copy_span = (overlap_end - overlap_start) as usize;
            let dst_start = (overlap_start - offset) as usize;

            let pinned = if is_visual_slot(&slot.path) {
                self.visual_snapshot(
                    &chunk.slug,
                    state,
                    slot_rel == 0 && slot.path.ends_with(".vmdl_c"),
                    slot_rel == 0 && slot.path.ends_with(".vmat_c")
                        && chunk.vanilla_stock_paths.contains_key(&slot.path),
                )
            } else {
                None
            };
            let state = pinned.as_deref().unwrap_or(state);
            let payload = if slot.path.ends_with(".vsnd_c") || slot.path.ends_with(".vsndevts_c") {
                self.read_sound(&self.sound_reads, chunk, state, &slot.path)
            } else if let Some(g) = extract_model_slot_gen(&slot.path) {
                // A model can request a material again after the owner changes skins.
                let mut files = write_or_recover(&self.model_files);
                if let Some(bytes) = files.get(&slot.path) {
                    Some(bytes.clone())
                } else {
                    let bytes = self.resolve_slot_payload(chunk, state, &slot.path);
                    if let Some(data) = &bytes {
                        write_or_recover(&self.model_reads).insert((chunk.slug.clone(), g));
                        files.insert(slot.path.clone(), data.clone());
                    }
                    bytes
                }
            } else {
                self.resolve_slot_payload(chunk, state, &slot.path)
            };
            let payload_len = payload.as_ref().map(|b| b.len()).unwrap_or(0);
            let logical_rel = slot_rel.saturating_add(slot.preload_len as usize);
            if let Some(bytes) = &payload
                && logical_rel < bytes.len()
            {
                if state.slot_payload(&slot.path, chunk.vanilla_stock_paths.contains_key(&slot.path))
                    .is_some_and(|active| Arc::ptr_eq(&active, bytes))
                {
                    let used = if is_visual_slot(&slot.path) { &state.visual_used } else { &state.audio_used };
                    used.store(true, Ordering::Relaxed);
                }
                let avail = (bytes.len() - logical_rel).min(copy_span);
                out[dst_start..dst_start + avail]
                    .copy_from_slice(&bytes[logical_rel..logical_rel + avail]);
            }

            if slot_rel == 0 {
                if slot.path.starts_with("sounds/") {
                    let already_recorded = read_or_recover(&self.audio_reads_since_reset)
                        .contains(&chunk.slug);
                    if !already_recorded {
                        write_or_recover(&self.audio_reads_since_reset).insert(chunk.slug.clone());
                    }
                }
                let entry = ReadLogEntry {
                    chunk_name: chunk.file_name.clone(),
                    hero_slug: chunk.slug.clone(),
                    slot_path: slot.path.clone(),
                    state_label: state.label.clone(),
                    slot_rel_offset: slot_rel as u64,
                    read_len: copy_span,
                    payload_len,
                };
                if self.verbose_reads {
                    eprintln!(
                        "[glamour-vfs] READ {} | hero={} | state={} | slot={} | payload={}B | read={}B",
                        entry.chunk_name,
                        entry.hero_slug,
                        entry.state_label,
                        entry.slot_path,
                        entry.payload_len,
                        entry.read_len
                    );
                }
                let mut log = write_or_recover(&self.read_log);
                if log.len() >= 1024 {
                    log.drain(..256);
                }
                log.push(entry);
            }

            cur_off = overlap_end;
            idx += 1;
        }
    }
}

pub(crate) fn normalize_slug(slug: &str) -> String {
    slug.trim().to_ascii_lowercase()
}

fn is_visual_slot(path: &str) -> bool {
    path.ends_with(".vmdl_c") || path.ends_with(".vmat_c") || path.starts_with("models/glamour/")
}

#[derive(PartialEq, Eq)]
enum ChunkReadKind {
    Visual,
    SoundEvents,
    AudioStream,
}

// Dynamic event roots wait before their first result is pinned. Streaming clips
// bypass both gates, and static event roots already live in the directory VPK.
fn chunk_read_kind(chunk: &HeroChunkLayout, offset: u64, size: usize) -> ChunkReadKind {
    let mut kind = ChunkReadKind::AudioStream;
    let end_off = offset.saturating_add(size as u64);
    let mut idx = chunk
        .slots
        .partition_point(|s| s.offset.saturating_add(s.length as u64) <= offset);
    while idx < chunk.slots.len() {
        let slot = &chunk.slots[idx];
        if slot.offset >= end_off {
            break;
        }
        if is_visual_slot(&slot.path) {
            return ChunkReadKind::Visual;
        }
        if slot.path.ends_with(".vsndevts_c") {
            kind = ChunkReadKind::SoundEvents;
        }
        idx += 1;
    }
    kind
}

pub(crate) fn extract_model_slot_gen(path: &str) -> Option<u8> {
    let rest = path.strip_prefix("models/glamour/")?;
    let (_, after_slug) = rest.split_once('/')?;
    let gen_str = after_slug.strip_prefix('r')?.split_once('/')?.0;
    gen_str.parse::<u8>().ok()
}

pub(crate) fn extract_sfx_slot_gen(path: &str) -> Option<u8> {
    let rest = path.strip_prefix("sounds/glamour/")?;
    let (_, after_slug) = rest.split_once('/')?;
    let (gen_part, file_part) = after_slug.split_once('/')?;
    if !file_part.starts_with("sfx_") {
        return None;
    }
    gen_part.strip_prefix('r')?.parse::<u8>().ok()
}

pub(crate) fn extract_vo_slot_gen(path: &str) -> Option<u8> {
    let rest = path.strip_prefix("sounds/glamour/")?;
    let (_, after_slug) = rest.split_once('/')?;
    let (gen_part, file_part) = after_slug.split_once('/')?;
    if !file_part.starts_with("vo_") {
        return None;
    }
    gen_part.strip_prefix('r')?.parse::<u8>().ok()
}

fn is_hero_sfx_slot_path(path: &str, norm_slug: &str) -> bool {
    let Some(rest) = path.strip_prefix("sounds/glamour/") else {
        return false;
    };
    let Some((slug, after_slug)) = rest.split_once('/') else {
        return false;
    };
    if slug != norm_slug {
        return false;
    }
    let Some((gen_part, file_part)) = after_slug.split_once('/') else {
        return false;
    };
    gen_part.starts_with('r')
        && gen_part.len() > 1
        && gen_part[1..].bytes().all(|b| b.is_ascii_digit())
        && file_part.starts_with("sfx_")
}

fn is_hero_vo_slot_path(path: &str, norm_slug: &str) -> bool {
    let Some(rest) = path.strip_prefix("sounds/glamour/") else {
        return false;
    };
    let Some((slug, after_slug)) = rest.split_once('/') else {
        return false;
    };
    if slug != norm_slug {
        return false;
    }
    let Some((gen_part, file_part)) = after_slug.split_once('/') else {
        return false;
    };
    gen_part.starts_with('r')
        && gen_part.len() > 1
        && gen_part[1..].bytes().all(|b| b.is_ascii_digit())
        && file_part.starts_with("vo_")
}

pub(crate) fn is_vo_soundevent_path(path: &str, known_vo_se: Option<&str>) -> bool {
    if !path.ends_with(".vsndevts_c") {
        return false;
    }
    if known_vo_se == Some(path) {
        return true;
    }
    path.starts_with("soundevents/vo/") || path.contains("/generated_vo_")
}

fn infer_subsystem_gens<'a, I>(paths: I, fallback_gen: u8) -> (u8, u8, u8)
where
    I: Iterator<Item = &'a String>,
{
    let mut model_gen: Option<u8> = None;
    let mut sfx_gen: Option<u8> = None;
    let mut vo_gen: Option<u8> = None;
    for p in paths {
        if let Some(g) = extract_model_slot_gen(p) {
            model_gen = Some(model_gen.map_or(g, |prev| prev.max(g)));
        } else if let Some(g) = extract_sfx_slot_gen(p) {
            sfx_gen = Some(sfx_gen.map_or(g, |prev| prev.max(g)));
        } else if let Some(g) = extract_vo_slot_gen(p) {
            vo_gen = Some(vo_gen.map_or(g, |prev| prev.max(g)));
        }
    }
    (
        model_gen.unwrap_or(fallback_gen % NUM_MODEL_ROTATING_GENS),
        sfx_gen.unwrap_or(fallback_gen % NUM_SFX_ROTATING_GENS),
        vo_gen.unwrap_or(fallback_gen % NUM_VO_ROTATING_GENS),
    )
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn lock_or_recover<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn read_or_recover<T>(rw: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    rw.read().unwrap_or_else(|e| e.into_inner())
}

fn write_or_recover<T>(rw: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    rw.write().unwrap_or_else(|e| e.into_inner())
}

fn align_up_u64(n: u64, align: u64) -> u64 {
    (n + (align - 1)) & !(align - 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use glamour_vrf::hero_catalog::HeroCatalog;

    #[test]
    fn menu_pack_reads_keep_open_entry_after_replacement_even_at_budget() {
        let path = "sounds/ui/start.vsnd_c";
        let bad = "sounds/ui/bad.vsnd_c";
        let stock = Arc::new(crate::tests::build_synthetic_in_memory_vpk(&[(path, b"stock"), (bad, b"stock")]));
        let bank = VirtualVpkBank::build_layout(stock, &[], &BTreeMap::new(), &HashMap::new(),
            1, false, false, &[(path.into(), 64), (bad.into(), 64)].into()).unwrap();
        let file = std::env::temp_dir().join(format!("glamour-pins-{}.vpk", std::process::id()));
        let mut payload = [0u8; 32];
        payload[0] = 16;
        payload[4] = 12;
        payload[31] = 42;
        let specs = [path, bad].map(|name| VpkDirSpec {
            path: name.into(), crc32: 0, archive_index: VPK_INLINE_ARCHIVE,
            entry_length: 16, entry_offset: if name == path { 0 } else { 16 },
        });
        let pack = glamour_vrf::vpk::build_vpk_v2_dir(&specs, &payload).unwrap();
        std::fs::write(&file, pack).unwrap();
        let source = Arc::new(VpkArchive::open(&file).unwrap());
        bank.set_local_audio([(path.into(), source.clone()), (bad.into(), source)].into());
        write_or_recover(&bank.sound_reads).pinned_bytes = SOUND_PIN_MAX_BYTES;
        let read = |name| {
            let (idx, slot) = bank.locate_slot(LOCAL_AUDIO, name).unwrap();
            bank.read_chunk(idx, slot.offset, 16)
        };
        assert_eq!(read(path), payload[..16]);
        assert!(read(bad).starts_with(b"stock"));
        std::fs::remove_file(&file).unwrap();
        std::fs::write(&file, b"replacement").unwrap();
        bank.clear_probe_read_state();
        bank.begin_match_visual_reads();
        bank.set_local_audio(HashMap::new());
        assert_eq!(read(path), payload[..16]);
        assert!(bank.audio_restart_pending(0));
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn sound_pin_budget_preserves_prior_reads_and_locks_in_stock_fallback() {
        let original = "sounds/hero/nano/cast.vsnd_c";
        let stock = crate::tests::build_synthetic_in_memory_vpk(&[(original, b"stock")]);
        let hero = HeroRootPaths {
            slug: "nano".into(),
            model_vmdl_c: None,
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        let bank = VirtualVpkBank::build(&stock, &[hero], 1, false).unwrap();
        let first = "sounds/glamour/nano/r0/sfx_sm_000.vsnd_c";
        let second = "sounds/glamour/nano/r0/sfx_sm_001.vsnd_c";
        let third = "sounds/glamour/nano/r0/sfx_sm_002.vsnd_c";
        bank.register_vanilla_fallbacks("nano", &[(second.into(), original.into())].into());
        let mount = |payload: &[u8]| {
            let files = [first, second, third].map(|p| (p.into(), payload.to_vec()));
            bank.replace_hero_audio_layer("nano", "pack", 0, files.into()).unwrap();
        };
        let read = |path: &str| {
            let (chunk, slot) = bank.locate_slot("nano", path).unwrap();
            bank.read_chunk(chunk, slot.offset, 5)
        };
        bank.begin_match_visual_reads();
        let reads = bank.sound_reads.clone();
        write_or_recover(&reads).pinned_bytes = SOUND_PIN_MAX_BYTES - 5;
        mount(b"first");
        assert_eq!(read(first), b"first");
        assert_eq!(read(first), b"first");
        assert_eq!(read(second), b"stock");
        assert_eq!(read(third), [0; 5]);
        assert_eq!(read_or_recover(&reads).pinned_bytes, SOUND_PIN_MAX_BYTES);
        mount(b"other");
        bank.register_vanilla_fallbacks("nano", &[(second.into(), "sounds/other.vsnd_c".into())].into());
        assert_eq!(read(first), b"first");
        assert_eq!(read(second), b"stock");
        assert_eq!(read(third), [0; 5]);
        bank.begin_match_visual_reads();
        assert_eq!(read(second), b"stock");
    }

    #[test]
    fn stock_virtual_vpk_chunks_stay_within_signed_2gib_limit() {
        let Some(stock_path) = glamour_vrf::discover_stock_vpk_path() else {
            return;
        };
        let stock = VpkArchive::open(stock_path).unwrap();
        let catalog = HeroCatalog::from_stock_vpk(&stock).unwrap();
        let mut folders = BTreeMap::<_, HashSet<_>>::new();
        for path in stock.entries.keys().filter(|p| {
            p.starts_with("models/abilities/") || p.starts_with("models/weapons/")
        }) {
            let folder = path.split('/').take(3).collect::<Vec<_>>().join("/");
            folders.entry(folder).or_default().extend(catalog.owners_of(path));
        }
        folders.retain(|_, owners| owners.len() > 1);
        eprintln!("shared accessory folders {folders:?}");
        for kind in ["abilities", "weapons"] {
            for alias in ["atlas_2", "shared", "global", "common"] {
                let probe = format!("models/{kind}/{alias}/probe.vmdl_c");
                assert!(catalog.owners_of(&probe).is_empty(), "{probe}");
            }
            for slug in catalog.heroes.keys() {
                let probe = format!("models/{kind}/{slug}/probe.vmdl_c");
                assert_eq!(catalog.owners_of(&probe), std::slice::from_ref(slug));
            }
        }
        let heroes: Vec<HeroRootPaths> =
            catalog.heroes.values().map(|h| h.roots.clone()).collect();
        let bank = VirtualVpkBank::build(&stock, &heroes, 4, false).unwrap();
        assert!(!bank.chunks.is_empty());
        let directory = VpkArchive::from_bytes((*bank.dir_vpk_bytes).clone()).unwrap();
        for kind in ["sfx", "vo", "model"] {
            let slots = bank.chunks.iter().flat_map(|c| &c.slots).filter(|s| match kind {
                "sfx" => extract_sfx_slot_gen(&s.path) == Some(0),
                "vo" => extract_vo_slot_gen(&s.path) == Some(0),
                _ => extract_model_slot_gen(&s.path) == Some(0),
            }).collect::<Vec<_>>();
            eprintln!("{kind} slots={} virtual={} directory_leaf_bytes={}", slots.len(),
                slots.iter().map(|s| u64::from(s.length)).sum::<u64>(),
                slots.iter().map(|s| s.path.rsplit('/').next().unwrap().split('.').next().unwrap().len()+19).sum::<usize>());
        }
        eprintln!("directory={} chunks={} largest={}", bank.dir_vpk_bytes.len(), bank.chunks.len(),
            bank.chunks.iter().map(|c| c.total_size).max().unwrap());
        assert_eq!(directory.version, 2);
        assert_eq!(&bank.dir_vpk_bytes[16..20], &[0; 4]);
        assert_eq!(directory.entries.len(), bank.chunks.iter().map(|c| c.slots.len()).sum::<usize>());
        for chunk in &bank.chunks {
            let mut end = 0;
            for slot in &chunk.slots {
                let entry = &directory.entries[&slot.path];
                assert!(entry.preload.is_empty());
                assert_eq!(entry.archive_index, chunk.archive_index);
                assert_eq!(entry.entry_offset as u64, slot.offset);
                assert_eq!(entry.entry_length, slot.length);
                assert!(slot.offset >= end);
                end = slot.offset + u64::from(slot.length);
                assert!(end <= chunk.total_size);
            }
        }
        if let Some(path) = glamour_vrf::env_test_vpk_path("GLAMOUR_TEST_FULL_MOD") {
            let peer = VpkArchive::open(path).unwrap();
            let hero = &catalog.heroes["familiar"].roots;
            let bundle = glamour_vrf::remap::remap_with_catalog(
                &stock, &peer, hero, 0, Some(&catalog),
            ).unwrap();
            let mut count = 0;
            for (path, bytes) in &bundle.files {
                assert!(directory.contains(path), "{path}");
                if path.ends_with(".vmat_c") {
                    count += 1;
                    let mat = glamour_vrf::vrf::VrfResource::parse(bytes).unwrap();
                    for entry in mat.rerl_entries().unwrap() {
                        let target = format!("{}_c", entry.path.trim_end_matches("_c"));
                        assert!(directory.contains(&target) || stock.contains(&target), "{path} -> {target}");
                    }
                }
            }
            eprintln!("verified {count} materials");
            assert!(count > 0);
        }
        if std::env::var_os("GLAMOUR_TEST_ALL_SLOT_READS").is_some() {
            check_slot_reads(&bank);
        }
        for chunk in &bank.chunks {
            assert!(
                chunk.total_size <= i32::MAX as u64,
                "hero chunk {} exceeded signed 2 GiB offset limit ({} bytes)",
                chunk.file_name,
                chunk.total_size
            );
        }
    }

    fn check_slot_reads(bank: &VirtualVpkBank) {
        let mut buf = Vec::new();
        let mut zeros = Vec::new();
        for stage in 0..4 {
            for slug in bank.chunks_by_hero.keys() {
                let files = bank.hero_chunks(slug)
                    .flat_map(|(_, c)| &c.slots)
                    .filter(|s| stage == 2 || (stage == 1 && is_visual_slot(&s.path)))
                    .map(|s| (s.path.clone(), vec![stage; 13]))
                    .collect();
                bank.set_hero_state(slug, HeroActiveState::from_files("test", 0, files)).unwrap();
            }
            for (idx, chunk) in bank.chunks.iter().enumerate() {
                for slot in &chunk.slots {
                    let expected_stage = if slot.path.ends_with(".vsnd_c") || slot.path.ends_with(".vsndevts_c") {
                        0
                    } else if extract_model_slot_gen(&slot.path).is_some() {
                        stage.min(1)
                    } else {
                        stage
                    };
                    let payload = if expected_stage == 2 || (expected_stage == 1 && is_visual_slot(&slot.path)) {
                        vec![expected_stage; 13]
                    } else if let Some(path) = chunk.vanilla_stock_paths.get(&slot.path) {
                        bank.stock.read_entry(path).unwrap()
                    } else {
                        Vec::new()
                    };
                    let n = slot.length as usize;
                    buf.resize(n, 0);
                    zeros.resize(n, 0);
                    assert_eq!(bank.read_chunk_into(idx, slot.offset, &mut buf), n);
                    assert!(buf.starts_with(&payload), "{}", slot.path);
                    assert!(buf[payload.len()..] == zeros[payload.len()..], "{}", slot.path);
                    for start in [0, n / 2, n - 1, payload.len().saturating_sub(1)] {
                        let end = (start + 7).min(n);
                        assert_eq!(bank.read_chunk(idx, slot.offset + start as u64, end - start),
                            &buf[start..end], "{}", slot.path);
                    }
                }
            }
            eprintln!("verified stage {stage}");
        }
    }

    #[test]
    fn sound_read_survives_concurrent_switches() {
        let stock = VpkArchive::from_bytes(
            glamour_vrf::vpk::build_vpk_v2_dir(&[], &[]).unwrap(),
        ).unwrap();
        let hero = HeroRootPaths {
            slug: "atlas".into(),
            model_vmdl_c: None,
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        let bank = VirtualVpkBank::build(&stock, &[hero], 1, false).unwrap();
        let slot = bank.chunks[0].slots.iter().find(|s| s.path.ends_with(".vsnd_c")).unwrap();
        let mount = |byte| {
            let files = BTreeMap::from([(slot.path.clone(), vec![byte; 4096])]);
            bank.set_hero_state("atlas", HeroActiveState::from_files("test", 0, files)).unwrap();
        };
        mount(1);
        bank.begin_match_visual_reads();
        assert_eq!(bank.read_chunk(0, slot.offset + 4095, 1), [1]);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for i in 0..1024 {
                    mount(2 + (i % 2) as u8);
                }
            });
            for _ in 0..2 {
                scope.spawn(|| {
                    for _ in 0..1024 {
                        assert_eq!(bank.read_chunk(0, slot.offset, 4096), [1; 4096]);
                    }
                });
            }
        });
        assert_eq!(read_or_recover(&bank.sound_reads).paths.len(), 1);
        assert!(bank.recent_reads(2048).len() <= 1024);
        bank.begin_match_visual_reads();
        assert_eq!(bank.read_chunk(0, slot.offset, 4096), [1; 4096]);
    }
}
