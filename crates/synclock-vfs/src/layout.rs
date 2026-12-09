//! Pre-slotted virtual VPK layout, lazy vanilla fallback cache, and bounded map-load sync gates.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::Instant;

use synclock_vrf::remap::{
    HeroRootPaths, RemappedHeroBundle, SLOT_ROOT_MODEL_MIN_SIZE, SLOT_ROOT_SE_SIZE,
    SLOT_ROOT_VO_SE_SIZE, hero_generation_slots,
};
use synclock_vrf::vpk::{
    VPK_INLINE_ARCHIVE, VpkArchive, VpkDirSpec, build_vpk_v2_dir, crc32, normalize_path,
};

use crate::{Error, Result};

const CHUNK_ALIGN: u64 = 4096;
const VANILLA_CACHE_MAX_ENTRIES: usize = 128;

#[derive(Debug, Clone)]
pub struct VirtualSlot {
    pub path: String,
    pub offset: u64,
    pub length: u32,
}

#[derive(Debug, Clone)]
pub struct HeroChunkLayout {
    pub slug: String,
    pub archive_index: u16,
    pub file_name: String,
    pub total_size: u64,
    /// Sorted by ascending `offset`, non-overlapping.
    pub slots: Vec<VirtualSlot>,
    /// Slot path -> stock `pak01_dir.vpk` path for lazy vanilla fallback reads.
    pub vanilla_stock_paths: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct HeroActiveState {
    pub label: String,
    pub generation: u8,
    pub files: HashMap<String, Arc<Vec<u8>>>,
}

impl HeroActiveState {
    pub fn vanilla() -> Self {
        Self {
            label: "vanilla".into(),
            generation: 0,
            files: HashMap::new(),
        }
    }

    pub fn from_files(
        label: impl Into<String>,
        generation: u8,
        files: BTreeMap<String, Vec<u8>>,
    ) -> Self {
        let map = files
            .into_iter()
            .map(|(k, v)| (normalize_path(&k), Arc::new(v)))
            .collect();
        Self {
            label: label.into(),
            generation,
            files: map,
        }
    }

    pub fn from_bundle(label: impl Into<String>, generation: u8, bundle: &RemappedHeroBundle) -> Self {
        let files = bundle
            .files
            .iter()
            .map(|(k, v)| (normalize_path(k), Arc::new(v.clone())))
            .collect();
        Self {
            label: label.into(),
            generation,
            files,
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
    deadline: Instant,
    missed_window: bool,
}

pub struct VirtualVpkBank {
    pub dir_vpk_bytes: Arc<Vec<u8>>,
    pub chunks: Vec<HeroChunkLayout>,
    stock: Arc<VpkArchive>,
    active: RwLock<HashMap<String, HeroActiveState>>,
    vanilla_cache: RwLock<HashMap<String, Arc<Vec<u8>>>>,
    sync_gates: Mutex<HashMap<String, HeroSyncGate>>,
    sync_cv: Condvar,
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
    /// - Allocates one virtual chunk (`pak01_001.vpk` .. `pak01_NNN.vpk`) per hero without eagerly
    ///   reading vanilla `.vmdl_c`/`.vsnd_c` payloads into RAM.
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
        let mut dir_specs = Vec::new();
        let mut inline_data = Vec::new();

        for (raw_path, bytes) in static_inline_files {
            let norm = normalize_path(raw_path);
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

        let mut chunks = Vec::with_capacity(heroes.len());
        let mut active_map = HashMap::with_capacity(heroes.len());

        for (idx, hero) in heroes.iter().enumerate() {
            let archive_index = (idx + 1) as u16;
            let file_name = format!("pak01_{archive_index:03}.vpk");
            let mut offset: u64 = 0;
            let mut slots = Vec::new();
            let mut vanilla_stock_paths = extra_vanilla_fallbacks
                .get(&hero.slug)
                .cloned()
                .unwrap_or_default();

            let mut push_slot = |path: String, length: u32, vanilla_stock_path: Option<String>| -> Result<()> {
                let norm = normalize_path(&path);
                let off_u32 = u32::try_from(offset).map_err(|_| {
                    Error::Layout(format!(
                        "chunk '{file_name}' exceeded 4 GiB offset at '{norm}'"
                    ))
                })?;
                if offset + (length as u64) > (i32::MAX as u64) {
                    return Err(Error::Layout(format!(
                        "chunk '{file_name}' exceeded 2 GiB safe signed offset limit at '{norm}'"
                    )));
                }
                dir_specs.push(VpkDirSpec {
                    path: norm.clone(),
                    crc32: 0,
                    archive_index,
                    entry_offset: off_u32,
                    entry_length: length,
                });
                slots.push(VirtualSlot {
                    path: norm.clone(),
                    offset,
                    length,
                });
                if let Some(sp) = vanilla_stock_path {
                    vanilla_stock_paths.insert(norm, normalize_path(&sp));
                }
                offset = align_up_u64(offset + length as u64, CHUNK_ALIGN);
                Ok(())
            };

            if let Some(model_path) = &hero.model_vmdl_c {
                let norm = normalize_path(model_path);
                if let Some(entry) = stock.get(&norm) {
                    let vanilla_len = (entry.preload.len() + entry.entry_length as usize) as u32;
                    let slot_len = vanilla_len
                        .saturating_add(4 * 1024 * 1024)
                        .max(SLOT_ROOT_MODEL_MIN_SIZE);
                    push_slot(norm.clone(), slot_len, Some(norm))?;
                }
            }
            if let Some(se_path) = &hero.hero_soundevents_c {
                let norm = normalize_path(se_path);
                if !static_inline_files.contains_key(&norm)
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
                if !static_inline_files.contains_key(&norm)
                    && let Some(entry) = stock.get(&norm)
                {
                    let vanilla_len = (entry.preload.len() + entry.entry_length as usize) as u32;
                    let slot_len = vanilla_len
                        .saturating_add(64 * 1024)
                        .max(SLOT_ROOT_VO_SE_SIZE);
                    push_slot(norm.clone(), slot_len, Some(norm))?;
                }
            }

            for gen_idx in 0..num_generations {
                for (slot_path, slot_len) in hero_generation_slots(&hero.slug, gen_idx) {
                    push_slot(slot_path, slot_len, None)?;
                }
            }

            chunks.push(HeroChunkLayout {
                slug: hero.slug.clone(),
                archive_index,
                file_name,
                total_size: offset,
                slots,
                vanilla_stock_paths,
            });
            active_map.insert(hero.slug.clone(), HeroActiveState::vanilla());
        }

        let dir_vpk_bytes = Arc::new(build_vpk_v2_dir(&dir_specs, &inline_data)?);
        Ok(Self {
            dir_vpk_bytes,
            chunks,
            stock,
            active: RwLock::new(active_map),
            vanilla_cache: RwLock::new(HashMap::new()),
            sync_gates: Mutex::new(HashMap::new()),
            sync_cv: Condvar::new(),
            read_log: RwLock::new(Vec::new()),
            verbose_reads,
        })
    }

    /// Registers a bounded wait gate on `slug` until `deadline` (e.g. 3.5 s on match load).
    /// Any `read_chunk` call on `slug` waits until `complete_hero_sync(slug)` or `deadline`.
    pub fn begin_hero_sync(&self, slug: &str, deadline: Instant) {
        let mut gates = self.sync_gates.lock().expect("sync_gates lock poisoned");
        gates.insert(
            slug.to_string(),
            HeroSyncGate {
                deadline,
                missed_window: false,
            },
        );
    }

    /// Releases the wait gate on `slug` and returns whether Deadlock already timed out waiting for it.
    pub fn complete_hero_sync(&self, slug: &str) -> bool {
        let missed = {
            let mut gates = self.sync_gates.lock().expect("sync_gates lock poisoned");
            gates.remove(slug).is_some_and(|g| g.missed_window)
        };
        self.sync_cv.notify_all();
        missed
    }

    /// Clears all pending sync gates (e.g. on match abort/disconnect).
    pub fn clear_all_sync_gates(&self) {
        {
            let mut gates = self.sync_gates.lock().expect("sync_gates lock poisoned");
            gates.clear();
        }
        self.sync_cv.notify_all();
    }

    fn wait_if_syncing(&self, slug: &str) {
        let mut gates = self.sync_gates.lock().expect("sync_gates lock poisoned");
        loop {
            let Some(gate) = gates.get_mut(slug) else {
                return;
            };
            let now = Instant::now();
            if now >= gate.deadline {
                gate.missed_window = true;
                return;
            }
            let remaining = gate.deadline - now;
            let (new_gates, wait_res) = self
                .sync_cv
                .wait_timeout(gates, remaining)
                .expect("sync_cv wait poisoned");
            gates = new_gates;
            if wait_res.timed_out() {
                if let Some(g) = gates.get_mut(slug) {
                    g.missed_window = true;
                }
                return;
            }
        }
    }

    pub fn set_hero_state(&self, slug: &str, state: HeroActiveState) -> Result<()> {
        let chunk = self
            .chunks
            .iter()
            .find(|c| c.slug == slug)
            .ok_or_else(|| Error::Layout(format!("unknown hero slug '{slug}'")))?;
        for (path, bytes) in &state.files {
            let slot = chunk
                .slots
                .iter()
                .find(|s| &s.path == path)
                .ok_or_else(|| Error::Layout(format!("path '{path}' not in hero '{slug}' layout")))?;
            if bytes.len() > slot.length as usize {
                return Err(Error::Layout(format!(
                    "file '{path}' ({} bytes) exceeds declared slot length {}",
                    bytes.len(),
                    slot.length
                )));
            }
        }
        let mut guard = self.active.write().expect("active state lock poisoned");
        guard.insert(slug.to_string(), state);
        Ok(())
    }

    /// Merges additional files (e.g., a new sound generation) into a hero's active state
    /// without wiping already-active visual or audio entries for other generations.
    pub fn merge_hero_files(
        &self,
        slug: &str,
        label: impl Into<String>,
        generation: u8,
        extra_files: BTreeMap<String, Vec<u8>>,
    ) -> Result<()> {
        let chunk = self
            .chunks
            .iter()
            .find(|c| c.slug == slug)
            .ok_or_else(|| Error::Layout(format!("unknown hero slug '{slug}'")))?;
        for (path, bytes) in &extra_files {
            let norm = normalize_path(path);
            let slot = chunk
                .slots
                .iter()
                .find(|s| s.path == norm)
                .ok_or_else(|| Error::Layout(format!("path '{norm}' not in hero '{slug}' layout")))?;
            if bytes.len() > slot.length as usize {
                return Err(Error::Layout(format!(
                    "file '{norm}' ({} bytes) exceeds declared slot length {}",
                    bytes.len(),
                    slot.length
                )));
            }
        }
        let mut guard = self.active.write().expect("active state lock poisoned");
        let entry = guard
            .entry(slug.to_string())
            .or_insert_with(HeroActiveState::vanilla);
        entry.label = label.into();
        entry.generation = generation;
        for (k, v) in extra_files {
            entry.files.insert(normalize_path(&k), Arc::new(v));
        }
        Ok(())
    }

    pub fn active_status(&self) -> Vec<(String, String, u8, usize)> {
        let guard = self.active.read().expect("active state lock poisoned");
        self.chunks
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
        let guard = self.read_log.read().expect("read log lock poisoned");
        let start = guard.len().saturating_sub(max);
        guard[start..].to_vec()
    }

    fn load_vanilla_lazy(&self, stock_path_c: &str) -> Option<Arc<Vec<u8>>> {
        if let Ok(cache) = self.vanilla_cache.read()
            && let Some(hit) = cache.get(stock_path_c)
        {
            return Some(Arc::clone(hit));
        }
        let bytes = self.stock.read_entry(stock_path_c).ok()?;
        let arc = Arc::new(bytes);
        if let Ok(mut cache) = self.vanilla_cache.write() {
            if cache.len() >= VANILLA_CACHE_MAX_ENTRIES {
                cache.clear();
            }
            cache.insert(stock_path_c.to_string(), Arc::clone(&arc));
        }
        Some(arc)
    }

    /// Reads exact bytes `[offset .. min(offset + size, total_size))` from virtual chunk `chunk_idx`.
    /// Waits up to the hero's sync deadline if a peer download is in progress, then serves exact
    /// zero-padded `EntryLength` bytes (never returning a short read).
    pub fn read_chunk(&self, chunk_idx: usize, offset: u64, size: usize) -> Vec<u8> {
        let chunk = &self.chunks[chunk_idx];
        if offset >= chunk.total_size || size == 0 {
            return Vec::new();
        }
        self.wait_if_syncing(&chunk.slug);

        let to_read = ((chunk.total_size - offset) as usize).min(size);
        let mut out = vec![0u8; to_read];

        let state = {
            let guard = self.active.read().expect("active state lock poisoned");
            guard
                .get(&chunk.slug)
                .cloned()
                .unwrap_or_else(HeroActiveState::vanilla)
        };

        let mut cur_off = offset;
        let end_off = offset + to_read as u64;
        let mut idx = chunk
            .slots
            .partition_point(|s| s.offset + (s.length as u64) <= cur_off);

        while idx < chunk.slots.len() && cur_off < end_off {
            let slot = &chunk.slots[idx];
            let slot_end = slot.offset + (slot.length as u64);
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

            let payload: Option<Arc<Vec<u8>>> = state
                .files
                .get(&slot.path)
                .cloned()
                .or_else(|| {
                    chunk
                        .vanilla_stock_paths
                        .get(&slot.path)
                        .and_then(|sp| self.load_vanilla_lazy(sp))
                });

            let payload_len = payload.as_ref().map(|b| b.len()).unwrap_or(0);
            if let Some(bytes) = &payload
                && slot_rel < bytes.len()
            {
                let avail = (bytes.len() - slot_rel).min(copy_span);
                out[dst_start..dst_start + avail]
                    .copy_from_slice(&bytes[slot_rel..slot_rel + avail]);
            }

            if slot_rel == 0 {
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
                        "[synclock-vfs] READ {} | hero={} | state={} | slot={} | payload={}B | read={}B",
                        entry.chunk_name,
                        entry.hero_slug,
                        entry.state_label,
                        entry.slot_path,
                        entry.payload_len,
                        entry.read_len
                    );
                }
                if let Ok(mut log) = self.read_log.write() {
                    if log.len() >= 1024 {
                        log.drain(..256);
                    }
                    log.push(entry);
                }
            }

            cur_off = overlap_end;
            idx += 1;
        }

        out
    }
}

fn align_up_u64(n: u64, align: u64) -> u64 {
    (n + (align - 1)) & !(align - 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use synclock_vrf::hero_catalog::HeroCatalog;

    #[test]
    fn stock_virtual_vpk_chunks_stay_within_signed_2gib_limit() {
        let stock_path = std::path::Path::new(
            "/mnt/fast/SteamLibrary/steamapps/common/Deadlock/game/citadel/pak01_dir.vpk",
        );
        if !stock_path.exists() {
            return;
        }
        let stock = VpkArchive::open(stock_path).unwrap();
        let catalog = HeroCatalog::from_stock_vpk(&stock).unwrap();
        let heroes: Vec<HeroRootPaths> =
            catalog.heroes.values().map(|h| h.roots.clone()).collect();
        let bank = VirtualVpkBank::build(&stock, &heroes, 4, false).unwrap();
        assert!(!bank.chunks.is_empty());
        for chunk in &bank.chunks {
            assert!(
                chunk.total_size <= i32::MAX as u64,
                "hero chunk {} exceeded signed 2 GiB offset limit ({} bytes)",
                chunk.file_name,
                chunk.total_size
            );
        }
    }
}
