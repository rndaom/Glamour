//! Core Glamour engine: coordinates the 46-hero virtual VPK, Solo Live Switcher,
//! Multiplayer Match Sync, LRU blob cache, and live Panorama UI state snapshots.

mod loadout;
mod peer_sync;
mod snapshot;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use glamour_safety::validator::SafetyPolicy;
use glamour_vfs::layout::VirtualVpkBank;
use glamour_vrf::hero_catalog::HeroCatalog;
use glamour_vrf::sound_switch::{
    EIGHT_TRACK_SOUNDSTACK_PATH, HeroSoundSlotPlan, build_convar_8track_soundstack,
};
use glamour_vrf::vpk::{MAX_UNTRUSTED_VPK_BYTES, VpkArchive};
use tokio::sync::broadcast;

use crate::Result;
use crate::config::{HeroModDescriptor, PeerStateWire, GlamourSettings, UiSyncProgress};
use crate::identity::DeviceIdentity;
use crate::library::LocalModLibrary;

pub const NUM_ROTATING_GENS: u8 = 4;

/// Side-effect requested by `GlamourEngine::handle_ui_command` for the async bridge/sync runtime.
#[derive(Debug, Clone)]
pub enum UiCommandEffect {
    None,
    FlagMod {
        slice_sha256: String,
        reason: String,
        gb_mod_id: Option<u64>,
    },
    FetchTrustedPeers(Vec<(String, HeroModDescriptor)>),
    SyncHeroLoadout(String),
    SyncAllLocalLoadouts,
    Multiple(Vec<UiCommandEffect>),
}

impl UiCommandEffect {
    pub fn from_vec(effects: Vec<UiCommandEffect>) -> Self {
        let mut flat = Vec::new();
        for eff in effects {
            eff.push_flat(&mut flat);
        }
        match flat.len() {
            0 => Self::None,
            1 => flat.pop().unwrap(),
            _ => Self::Multiple(flat),
        }
    }

    pub fn into_vec(self) -> Vec<UiCommandEffect> {
        let mut flat = Vec::new();
        self.push_flat(&mut flat);
        flat
    }

    fn push_flat(self, out: &mut Vec<UiCommandEffect>) {
        match self {
            Self::None => {}
            Self::Multiple(items) => {
                for item in items {
                    item.push_flat(out);
                }
            }
            other => out.push(other),
        }
    }
}

/// Effective local selection for a single hero (independent Skin + Audio slots).
#[derive(Debug, Clone)]
pub struct ActiveLocalHeroLoadout {
    pub skin: Option<crate::library::LocalHeroMod>,
    pub audio: Option<crate::library::LocalHeroMod>,
}

impl ActiveLocalHeroLoadout {
    pub fn slice_key(&self) -> Option<String> {
        match (&self.skin, &self.audio) {
            (None, None) => None,
            (Some(s), None) => Some(if s.has_both_layers() {
                format!("{}+vanilla-audio", s.slice_sha256)
            } else {
                s.slice_sha256.clone()
            }),
            (None, Some(a)) => Some(if a.has_both_layers() {
                format!("vanilla-skin+{}", a.slice_sha256)
            } else {
                a.slice_sha256.clone()
            }),
            (Some(s), Some(a)) if s.id == a.id => Some(s.slice_sha256.clone()),
            (Some(s), Some(a)) => Some(format!("{}+{}", s.slice_sha256, a.slice_sha256)),
        }
    }

    pub fn display_name(&self) -> String {
        match (&self.skin, &self.audio) {
            (None, None) => "Vanilla".into(),
            (Some(s), None) => s.display_name.clone(),
            (None, Some(a)) => a.display_name.clone(),
            (Some(s), Some(a)) if s.id == a.id => s.display_name.clone(),
            (Some(s), Some(a)) => format!("{} + {}", s.display_name, a.display_name),
        }
    }

    pub fn requires_split_upload(&self) -> bool {
        matches!((&self.skin, &self.audio), (Some(s), Some(a))
            if s.id != a.id || s.slice_byte_size > MAX_UNTRUSTED_VPK_BYTES as u64
                || s.summary.file_count() > glamour_vrf::vpk::MAX_UNTRUSTED_VPK_ENTRIES)
    }

    /// Apply the transfer limit to the files that will actually be sent.
    pub fn estimated_byte_size(&self) -> u64 {
        match (&self.skin, &self.audio) {
            (Some(s), Some(a)) if self.requires_split_upload() => {
                s.skin_byte_size().max(a.audio_byte_size())
            }
            (Some(m), Some(_)) => m.slice_byte_size,
            (Some(s), None) => s.skin_byte_size(),
            (None, Some(a)) => a.audio_byte_size(),
            (None, None) => 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerFetchPlan {
    pub need_primary: bool,
    pub need_audio_layer: bool,
}

#[derive(Debug, Clone)]
struct ActivePeerRecord {
    peer_id: String,
    hero_slug: String,
    player_name: String,
    descriptor: HeroModDescriptor,
    status: String,
    /// When false, status may describe only the independent audio layer.
    primary_requested: bool,
    visuals_allowed: bool,
    missed_window: bool,
    cached_vpk_path: Option<PathBuf>,
    /// True ONLY after the primary cached peer VPK passed `validate_hero_files` and Audio CDR.
    verified: bool,
    /// Cached path for a decoupled `descriptor.audio_layer` VPK (`blobs/<audio_sha>.vpk`).
    cached_audio_vpk_path: Option<PathBuf>,
    /// True ONLY after `cached_audio_vpk_path` passed `validate_hero_files` and Audio CDR.
    audio_verified: bool,
    /// The verified blob supplying the currently mounted audio, including combined packs.
    mounted_audio_path: Option<PathBuf>,
    /// In-flight or terminal status of the decoupled audio layer (if any).
    audio_status: Option<String>,
    /// True when the peer has custom audio held back strictly pending trust approval.
    audio_pending_approval: bool,
    /// True while this peer's verified assets are currently mounted inside `VirtualVpkBank`.
    mounted_in_bank: bool,
}

struct MutableState {
    blocked_layers: HashSet<(String, String, String)>,
    settings: GlamourSettings,
    /// Optional runtime-only `--server-url` / `GLAMOUR_SERVER_URL` override kept separate from
    /// `settings.server_url` so persisting UI settings never overwrites `settings.json` on disk.
    server_url_override: Option<String>,
    library: LocalModLibrary,
    mount_mode: Option<String>,
    sync_progress: Option<UiSyncProgress>,
    /// Current global sound generation index (`0..3`), sent to Panorama for `citadel_fake_number_of_games_played`.
    sound_gen: u8,
    /// Monotonic counter incremented on every `advance_sound_gen` so concurrent audio refresh
    /// loops never overwrite a newer generation's audio slots in `VirtualVpkBank`.
    sound_gen_epoch: u64,
    sound_history: [BTreeMap<String, String>; NUM_ROTATING_GENS as usize],
    direct_audio: Option<BTreeMap<String, String>>,
    model_history: HashMap<(String, u8), String>,
    /// Last selected visual generation for each hero.
    model_gen: HashMap<String, u8>,
    /// Monotonic match lifecycle epoch incremented on every match start and match end.
    match_epoch: u64,
    /// Current match state.
    in_match: bool,
    /// True when the player returned to `dl_hideout` mid-match (e.g. "Disconnect & Reload Skins")
    /// before `Lobby ... destroyed`, preserving mounted peer skins for Rejoin.
    in_hideout_during_match: bool,
    match_id: Option<String>,
    local_hero_slug: Option<String>,
    previous_local_hero: Option<String>,
    /// Current loaded map name from `console.log` (e.g. `"dl_hideout"`, `"new_player_basics"`, `"start"`).
    current_map: Option<String>,
    /// True only when connected to a local solo listen server (`127.0.0.1` / `Spawn Server`), never remote party/match.
    is_local_server: bool,
    /// Remembers whether the underlying server connection is local even while `in_match == true`,
    /// so returning to Hideout as a match ends preserves quick-reload eligibility.
    last_server_was_local: bool,
    /// True after a local 3D skin change until the next map load applies it.
    pending_skin_reload: bool,
    roster_names_by_hero: HashMap<String, String>,
    /// Confirmed hero slugs received from peers via `MatchRoom` (`peer_id -> hero_slug`).
    peer_confirmed_heroes: HashMap<String, String>,
    /// Latest peer list received from `MatchRoom` (used for unmodded/waiting UI cards, departure
    /// pruning, and re-evaluation when `ReportRoster` or settings arrive later).
    last_room_peers: Vec<PeerStateWire>,
    /// Actual R2 downloads by publisher and digest, retained across roster and room refreshes.
    r2_fallbacks: HashMap<String, HashSet<String>>,
    /// Active peers mapped by `hero_slug` -> `ActivePeerRecord`.
    peers_by_hero: BTreeMap<String, ActivePeerRecord>,
    /// Remote descriptors resolved/uploaded for our own local mods (`slice_sha256 -> HeroModDescriptor`).
    published_local_descriptors: HashMap<String, HeroModDescriptor>,
}

pub struct GlamourEngine {
    pub identity: DeviceIdentity,
    pub stock: Arc<VpkArchive>,
    pub catalog: Arc<HeroCatalog>,
    pub sound_plans: Arc<BTreeMap<String, HeroSoundSlotPlan>>,
    pub bank: Arc<VirtualVpkBank>,
    pub policy: SafetyPolicy,
    pub addons_dir: PathBuf,
    pub library_dir: PathBuf,
    pub config_path: PathBuf,
    pub cache_dir: PathBuf,
    state: RwLock<MutableState>,
    prepared: Mutex<peer_sync::PreparedCache>,
    cache_evict_lock: Mutex<()>,
    // Serialize peer snapshots through rename, including the final shutdown decision.
    sentinel_closed: Mutex<bool>,
    ui_tx: broadcast::Sender<String>,
    hero_confirmed_tx: broadcast::Sender<String>,
    loadout_updated_tx: broadcast::Sender<()>,
    bank_mutated_tx: broadcast::Sender<()>,
}

impl GlamourEngine {
    /// Initializes the full 46-hero Glamour engine:
    /// 1. Loads `HeroCatalog` from stock `scripts/heroes.vdata_c`.
    /// 2. Patches `soundstack_citadel_8track_parameters.vsndstck_c` and builds lazy multi-gen
    ///    `soundevents/hero/*.vsndevts_c` for every hero.
    /// 3. Embeds any compiled Panorama UI files (`static_ui_files`) inline in `pak01_dir.vpk`.
    /// 4. Scans `addons/` + `library/` to size original-path sound slots.
    /// 5. Builds `VirtualVpkBank` and activates initial solo loadouts.
    #[allow(clippy::too_many_arguments)]
    pub fn initialize(
        identity: DeviceIdentity,
        stock: Arc<VpkArchive>,
        addons_dir: &Path,
        library_dir: &Path,
        config_path: PathBuf,
        cache_dir: PathBuf,
        mut static_inline_files: BTreeMap<String, Vec<u8>>,
        verbose_reads: bool,
    ) -> Result<Arc<Self>> {
        let catalog = Arc::new(HeroCatalog::from_stock_vpk(&stock)?);
        let mut settings = GlamourSettings::load_or_default(&config_path);
        let policy = SafetyPolicy::default();

        std::fs::create_dir_all(&cache_dir)?;
        let sentinel_path = cache_dir.join("active_peers.json");
        let now = crate::identity::unix_now_secs();
        let mut changed = settings.refresh_quarantine(now);
        // Only an explicit crash shutdown turns a live mount list into a crash record.
        if let Ok(raw) = std::fs::read(&sentinel_path)
            && let Ok(crash) = serde_json::from_slice::<peer_sync::CrashRecord>(&raw)
        {
            settings.record_crash(crash.id, crash.read_hashes, crash.timestamp.min(now));
            settings.refresh_quarantine(now);
            changed = true;
        }
        if changed {
            settings.save(&config_path)?;
        }
        let _ = std::fs::remove_file(sentinel_path);

        // Patch 8track ConVar soundstack once. Skins do not need it, so a game update that
        // changes the file only turns off sound switching.
        let sound_switching = match build_convar_8track_soundstack(&stock) {
            Ok(patched_8track) => {
                static_inline_files.insert(EIGHT_TRACK_SOUNDSTACK_PATH.to_string(), patched_8track);
                true
            }
            Err(e) => {
                eprintln!("[glamour-agent] sound switching is off: cannot patch {EIGHT_TRACK_SOUNDSTACK_PATH}: {e}");
                false
            }
        };

        // Build lazy multi-gen soundevent plans for every playable hero.
        let mut sound_plans = BTreeMap::new();
        let mut extra_vanilla_fallbacks = HashMap::new();
        let mut hero_roots = Vec::with_capacity(catalog.heroes.len());

        for (slug, info) in &catalog.heroes {
            if sound_switching
                && let Some(se_path) = &info.roots.hero_soundevents_c
                && let Ok(plan) =
                    HeroSoundSlotPlan::build_lazy_for_catalog(&stock, &catalog, slug, se_path, NUM_ROTATING_GENS)
                        .inspect_err(|e| eprintln!("[glamour-agent] hero={slug} sound switching is off: {e}"))
            {
                static_inline_files.insert(
                    plan.soundevents_path_c.clone(),
                    plan.compiled_soundevents.clone(),
                );
                if let Some(voice) = &plan.voice {
                    static_inline_files.insert(
                        voice.soundevents_path_c.clone(),
                        voice.compiled_soundevents.clone(),
                    );
                }
                extra_vanilla_fallbacks.insert(
                    slug.clone(),
                    plan.lazy_vanilla_fallback_map(NUM_ROTATING_GENS),
                );
                sound_plans.insert(slug.clone(), plan);
            }
            hero_roots.push(info.roots.clone());
        }

        std::fs::create_dir_all(&cache_dir)?;
        let (library, scan_stats) = LocalModLibrary::scan_with_cache(
            &stock,
            &catalog,
            &sound_plans,
            addons_dir,
            library_dir,
            &policy,
            Some(&cache_dir),
        )?;
        let bank = Arc::new(VirtualVpkBank::build_catalog_layout(
            Arc::clone(&stock),
            &hero_roots,
            &static_inline_files,
            &extra_vanilla_fallbacks,
            NUM_ROTATING_GENS,
            verbose_reads,
            false,
            &library.local_sound_slots(&stock),
            Some(&catalog),
        )?);

        let shareable_heroes = library
            .by_hero
            .values()
            .filter(|mods| mods.iter().any(|m| !m.corrupt && !m.is_local_only()))
            .count();
        let total_mods: usize = library.by_hero.values().map(Vec::len).sum();
        let unsafe_or_corrupt_mods: usize = library
            .by_hero
            .values()
            .flat_map(|v| v.iter())
            .filter(|m| m.corrupt || m.is_local_only())
            .count();
        eprintln!(
            "[glamour-scan] scanned {} VPK(s) in {}ms (cache hits={}, misses={}, mods={}, shareable_heroes={}, local_only_or_corrupt={})",
            scan_stats.total_vpks,
            scan_stats.elapsed_ms,
            scan_stats.cache_hits,
            scan_stats.cache_misses,
            total_mods,
            shareable_heroes,
            unsafe_or_corrupt_mods
        );
        let (ui_tx, _) = broadcast::channel(64);
        let (hero_confirmed_tx, _) = broadcast::channel(32);
        let (loadout_updated_tx, _) = broadcast::channel(64);
        let (bank_mutated_tx, _) = broadcast::channel(64);

        let engine = Arc::new(Self {
            identity,
            stock,
            catalog,
            sound_plans: Arc::new(sound_plans),
            bank,
            policy,
            addons_dir: addons_dir.to_path_buf(),
            library_dir: library_dir.to_path_buf(),
            config_path,
            cache_dir,
            state: RwLock::new(MutableState {
                blocked_layers: HashSet::new(),
                settings,
                server_url_override: None,
                library,
                mount_mode: None,
                sync_progress: None,
                sound_gen: 0,
                sound_gen_epoch: 0,
                sound_history: Default::default(),
                direct_audio: None,
                model_history: HashMap::new(),
                model_gen: HashMap::new(),
                match_epoch: 0,
                in_match: false,
                in_hideout_during_match: false,
                match_id: None,
                local_hero_slug: None,
                previous_local_hero: None,
                current_map: None,
                is_local_server: false,
                last_server_was_local: false,
                pending_skin_reload: false,
                roster_names_by_hero: HashMap::new(),
                peer_confirmed_heroes: HashMap::new(),
                last_room_peers: Vec::new(),
                r2_fallbacks: HashMap::new(),
                peers_by_hero: BTreeMap::new(),
                published_local_descriptors: HashMap::new(),
            }),
            prepared: Mutex::default(),
            cache_evict_lock: Mutex::new(()),
            sentinel_closed: Mutex::new(false),
            ui_tx,
            hero_confirmed_tx,
            loadout_updated_tx,
            bank_mutated_tx,
        });

        engine.start_prepared_writer();

        // Apply initial solo loadouts to VirtualVpkBank.
        {
            let mut st = engine.state.write().unwrap();
            st.sound_history[0] = engine.audio_selection(&st);
        }
        engine.reapply_all_local_loadouts();
        Ok(engine)
    }

    pub fn subscribe_ui(&self) -> broadcast::Receiver<String> {
        self.ui_tx.subscribe()
    }

    pub fn subscribe_hero_confirmed(&self) -> broadcast::Receiver<String> {
        self.hero_confirmed_tx.subscribe()
    }

    pub fn subscribe_loadout_updated(&self) -> broadcast::Receiver<()> {
        self.loadout_updated_tx.subscribe()
    }

    pub fn subscribe_bank_mutated(&self) -> broadcast::Receiver<()> {
        self.bank_mutated_tx.subscribe()
    }

    pub(super) fn notify_bank_mutated(&self) {
        let _ = self.bank_mutated_tx.send(());
    }

    pub fn match_epoch(&self) -> u64 {
        self.state.read().unwrap().match_epoch
    }

    pub fn match_id(&self) -> Option<String> {
        self.state.read().unwrap().match_id.clone()
    }

    pub fn in_match(&self) -> bool {
        self.state.read().unwrap().in_match
    }

    pub fn sound_gen(&self) -> u8 {
        self.state.read().unwrap().sound_gen
    }

    /// Applies an in-memory runtime `--server-url` / `GLAMOUR_SERVER_URL` override without
    /// modifying or overwriting `settings.json` on disk (even across subsequent settings saves).
    pub fn set_server_url_override(&self, url: impl Into<String>) {
        let trimmed = url.into().trim().to_string();
        if !crate::config::is_valid_server_url(&trimmed) {
            return;
        }
        let mut st = self.state.write().unwrap();
        let effective = st
            .server_url_override
            .as_deref()
            .unwrap_or(&st.settings.server_url);
        if effective != trimmed {
            st.server_url_override = Some(trimmed);
            st.published_local_descriptors.clear();
        }
    }

    pub fn effective_server_url(&self) -> String {
        let st = self.state.read().unwrap();
        st.server_url_override
            .clone()
            .unwrap_or_else(|| st.settings.server_url.clone())
    }

    /// Persists `st.settings` to `self.config_path` while preserving any friend nicknames written
    /// concurrently to disk by the Desktop app for currently-trusted peers.
    fn save_settings_preserving_disk_names(&self, st: &mut MutableState) -> Result<()> {
        if self.config_path.exists() {
            let disk = GlamourSettings::load_or_default(&self.config_path);
            for (k, v) in disk.trusted_peer_names {
                let norm_k = k.trim().to_ascii_lowercase();
                if st
                    .settings
                    .trusted_peers
                    .iter()
                    .any(|p| p.eq_ignore_ascii_case(&norm_k))
                {
                    st.settings.trusted_peer_names.insert(norm_k, v);
                }
            }
        }
        st.settings.sanitize_in_place();
        st.settings.save(&self.config_path)
    }

    /// Clears all auto-quarantined crash-sentinel hashes and persists `settings.json`.
    pub fn clear_quarantined_hashes(&self) -> Result<usize> {
        let mut st = self.state.write().unwrap();
        let count = st.settings.quarantined_hashes.len();
        if count > 0 || !st.settings.crash_strikes.is_empty() {
            st.settings.clear_quarantine();
            self.save_settings_preserving_disk_names(&mut st)?;
        }
        Ok(count)
    }

    /// Looks up the active `peer_id` currently mapped to `(hero_slug, descriptor_sha256)`.
    pub fn peer_id_for_hero_hash(&self, hero_slug: &str, descriptor_sha256: &str) -> Option<String> {
        let st = self.state.read().unwrap();
        st.peers_by_hero
            .get(hero_slug)
            .filter(|p| p.descriptor.slice_sha256.eq_ignore_ascii_case(descriptor_sha256))
            .map(|p| p.peer_id.clone())
    }

    /// Returns true iff falling back from a failed GameBanana download to an R2 slice is permitted
    /// under current safety/trust settings (disabled when `streamer_sfw_only` is enabled or when
    /// stranger uploads are disallowed and the peer is not explicitly trusted).
    pub fn is_r2_fallback_allowed_for_peer(&self, peer_id: Option<&str>) -> bool {
        let st = self.state.read().unwrap();
        if st.settings.streamer_sfw_only {
            return false;
        }
        if st.settings.allow_stranger_uploads {
            return true;
        }
        peer_id.is_some_and(|pid| peer_sync::is_peer_trusted(&st.settings, pid))
    }

    /// Granular trust check for downloading an R2 slice containing `has_visuals` and/or `has_audio`.
    pub fn is_r2_allowed_for_descriptor(
        &self,
        peer_id: Option<&str>,
        has_visuals: bool,
        has_audio: bool,
    ) -> bool {
        let st = self.state.read().unwrap();
        if st.settings.streamer_sfw_only {
            return false;
        }
        if peer_id.is_some_and(|pid| peer_sync::is_peer_trusted(&st.settings, pid)) {
            return true;
        }
        (has_visuals && st.settings.allow_stranger_custom_skins)
            || (has_audio && st.settings.allow_stranger_custom_audio)
    }

    /// Strict granular trust check for caching an R2 fallback blob during background prefetch:
    /// every asset layer present in the descriptor must be permitted from untrusted R2 so
    /// prefetch never caches an unapproved layer under a GameBanana descriptor hash.
    pub fn is_r2_fully_allowed_for_descriptor(
        &self,
        peer_id: Option<&str>,
        has_visuals: bool,
        has_audio: bool,
    ) -> bool {
        let st = self.state.read().unwrap();
        if st.settings.streamer_sfw_only {
            return false;
        }
        if peer_id.is_some_and(|pid| peer_sync::is_peer_trusted(&st.settings, pid)) {
            return true;
        }
        (!has_visuals || st.settings.allow_stranger_custom_skins)
            && (!has_audio || st.settings.allow_stranger_custom_audio)
    }

    /// Downgrades an active peer's primary descriptor from `"gamebanana"` to `"r2"` when the
    /// GameBanana download failed and we fell back to an R2 slice, so `peer_layer_trust_policy`
    /// enforces granular stranger skin vs. audio rules on the actual R2 bytes.
    pub fn downgrade_peer_descriptor_to_r2(
        &self,
        req_epoch: u64,
        peer_id: Option<&str>,
        descriptor_sha256: &str,
        hero_slug: &str,
    ) {
        let mut st = self.state.write().unwrap();
        if !st.in_match || st.match_epoch != req_epoch {
            return;
        }
        let MutableState { peers_by_hero, r2_fallbacks, .. } = &mut *st;
        if let Some(rec) = peers_by_hero.get_mut(hero_slug)
            && peer_id.is_none_or(|pid| rec.peer_id == pid)
            && rec.descriptor.slice_sha256 == descriptor_sha256
            && rec.descriptor.source == "gamebanana"
        {
            let hashes = r2_fallbacks.entry(rec.peer_id.clone()).or_default();
            hashes.insert(descriptor_sha256.into());
            apply_r2_origins(&mut rec.descriptor, hashes);
        }
    }

    /// Downgrades an active peer's decoupled `audio_layer` from `"gamebanana"` to `"r2"` after
    /// falling back from GameBanana to R2 so audio trust policy evaluates against actual origin.
    pub fn downgrade_peer_audio_layer_to_r2(
        &self,
        req_epoch: u64,
        peer_id: Option<&str>,
        descriptor_sha256: &str,
        hero_slug: &str,
        audio_sha256: &str,
    ) {
        let mut st = self.state.write().unwrap();
        if !st.in_match || st.match_epoch != req_epoch {
            return;
        }
        let MutableState { peers_by_hero, r2_fallbacks, .. } = &mut *st;
        if let Some(rec) = peers_by_hero.get_mut(hero_slug)
            && peer_id.is_none_or(|pid| rec.peer_id == pid)
            && rec.descriptor.slice_sha256 == descriptor_sha256
            && let Some(ref al) = rec.descriptor.audio_layer
            && al.slice_sha256 == audio_sha256
            && al.source == "gamebanana"
        {
            let hashes = r2_fallbacks.entry(rec.peer_id.clone()).or_default();
            hashes.insert(audio_sha256.into());
            apply_r2_origins(&mut rec.descriptor, hashes);
        }
    }

    /// Determines which layers (primary slice and/or decoupled `audio_layer`) currently need
    /// downloading/verification for `(req_epoch, peer_id, hero_slug, desc)`.
    pub fn peer_fetch_plan(
        &self,
        req_epoch: u64,
        peer_id: Option<&str>,
        hero_slug: &str,
        desc: &HeroModDescriptor,
    ) -> PeerFetchPlan {
        let st = self.state.read().unwrap();
        if !st.in_match || st.match_epoch != req_epoch || !st.settings.enabled {
            return PeerFetchPlan {
                need_primary: false,
                need_audio_layer: false,
            };
        }
        let Some(rec) = st.peers_by_hero.get(hero_slug) else {
            let pid = peer_id.unwrap_or("");
            let policy = peer_sync::peer_layer_trust_policy(&st, hero_slug, pid, desc);
            return PeerFetchPlan {
                need_primary: policy.wants_primary,
                need_audio_layer: policy.wants_audio_layer,
            };
        };
        if let Some(expected_peer) = peer_id
            && rec.peer_id != expected_peer
        {
            return PeerFetchPlan {
                need_primary: false,
                need_audio_layer: false,
            };
        }
        if !rec
            .descriptor
            .slice_sha256
            .eq_ignore_ascii_case(&desc.slice_sha256)
        {
            return PeerFetchPlan {
                need_primary: false,
                need_audio_layer: false,
            };
        }
        let policy = peer_sync::peer_layer_trust_policy(
            &st,
            hero_slug,
            &rec.peer_id,
            &rec.descriptor,
        );
        let primary_ready =
            rec.verified && rec.cached_vpk_path.as_ref().is_some_and(|p| p.exists());
        let audio_ready = rec.audio_verified
            && rec
                .cached_audio_vpk_path
                .as_ref()
                .is_some_and(|p| p.exists());
        PeerFetchPlan {
            need_primary: policy.wants_primary && !primary_ready,
            need_audio_layer: policy.wants_audio_layer && !audio_ready
                && rec.descriptor.audio_layer.as_ref().map(|a| &a.slice_sha256)
                    == desc.audio_layer.as_ref().map(|a| &a.slice_sha256),
        }
    }

    pub fn set_mount_mode(&self, mode: impl Into<String>) {
        let mut st = self.state.write().unwrap();
        st.mount_mode = Some(mode.into());
        if st.mount_mode.as_deref() == Some("direct") {
            st.sound_gen = 0;
            st.direct_audio = Some(self.audio_selection(&st));
        }
    }

    pub fn local_hero_slug(&self) -> Option<String> {
        self.state.read().unwrap().local_hero_slug.clone()
    }

    pub fn peer_confirmed_hero(&self, peer_id: &str) -> Option<String> {
        self.state
            .read()
            .unwrap()
            .peer_confirmed_heroes
            .get(peer_id)
            .cloned()
    }

    pub fn settings(&self) -> GlamourSettings {
        let st = self.state.read().unwrap();
        let mut out = st.settings.clone();
        if let Some(ref ovr) = st.server_url_override {
            out.server_url = ovr.clone();
        }
        out
    }

    pub fn set_sync_progress(&self, progress: Option<UiSyncProgress>) {
        {
            let mut st = self.state.write().unwrap();
            if st.sync_progress == progress {
                return;
            }
            st.sync_progress = progress;
        }
        self.broadcast_snapshot();
    }

    pub fn local_library_snapshot(&self) -> LocalModLibrary {
        self.state.read().unwrap().library.clone()
    }
}

fn apply_r2_origins(desc: &mut HeroModDescriptor, hashes: &HashSet<String>) {
    if hashes.contains(&desc.slice_sha256) {
        desc.source = "r2".into();
        desc.download_url = None;
        desc.gb_file_id = None;
        desc.verified_sfw = false;
    }
    if let Some(al) = &mut desc.audio_layer && hashes.contains(&al.slice_sha256) {
        al.source = "r2".into();
        al.download_url = None;
        al.gb_file_id = None;
        al.verified_sfw = false;
    }
}

impl GlamourEngine {
    fn model_target(&self, st: &MutableState, slug: &str, id: &str) -> Option<u8> {
        let current = st.model_gen.get(slug).copied().unwrap_or_default();
        let count = glamour_vrf::remap::NUM_MODEL_ROTATING_GENS;
        if !st.model_gen.contains_key(slug) && !self.bank.model_generation_read(slug, 0) {
            return Some(0);
        }
        (0..count).find(|&g| st.model_history.get(&(slug.into(), g)).is_some_and(|held| held == id))
            .or_else(|| (0..count).map(|i| (current + i + 1) % count)
                .find(|&g| !self.bank.model_generation_read(slug, g)))
    }

    fn audio_selection(&self, st: &MutableState) -> BTreeMap<String, String> {
        let mut ids = BTreeMap::new();
        if !st.settings.enabled {
            return ids;
        }
        if st.mount_mode.as_deref() == Some("direct")
            && let Some(pack) = st.library.selected_audio_pack(&st.settings)
        {
            ids.insert(glamour_vfs::layout::LOCAL_AUDIO.into(), pack.pack_id.clone());
        }
        for slug in self.catalog.heroes.keys() {
            if let Some(peer) = st.peers_by_hero.get(slug)
                && peer_sync::peer_layer_trust_policy(st, slug, &peer.peer_id, &peer.descriptor).audio_allowed
            {
                if let Some(layer) = &peer.descriptor.audio_layer {
                    if peer.audio_verified {
                        ids.insert(slug.clone(), layer.slice_sha256.clone());
                        continue;
                    }
                } else if peer.verified && peer.descriptor.has_audio {
                    ids.insert(slug.clone(), peer.descriptor.slice_sha256.clone());
                    continue;
                }
            }
            if (!st.in_match || st.mount_mode.as_deref() == Some("direct")
                || !st.settings.vanilla_when_peer_unmodded || st.local_hero_slug.as_ref() == Some(slug))
                && let Some(id) = loadout::resolve_selected_audio_id(st, slug)
                && let Some(m) = st.library.find_mod(slug, &id)
            {
                ids.insert(slug.clone(), m.slice_sha256.clone());
            }
        }
        ids
    }

    fn sound_target(&self, st: &MutableState, wanted: &BTreeMap<String, String>) -> u8 {
        if st.mount_mode.as_deref() == Some("direct") {
            return 0;
        }
        let cur = st.sound_gen;
        let current = &st.sound_history[cur as usize];
        if current == wanted {
            return cur;
        }
        let changed = |slug: &str| current.get(slug) != wanted.get(slug);
        let order = (1..NUM_ROTATING_GENS).map(|i| (cur + i) % NUM_ROTATING_GENS);
        for exact in [true, false] {
            for g in order.clone() {
                let held = &st.sound_history[g as usize];
                if self.catalog.heroes.keys().all(|slug| {
                    held.get(slug) == wanted.get(slug)
                        || ((!exact || !changed(slug)) && !self.bank.effect_generation_read(slug, g))
                }) {
                    return g;
                }
            }
        }
        // Every slot holds a sound the game already read for some hero. Play the right sounds
        // for the heroes in this match, then for as many others as possible.
        let conflicts = |slug: &str, g: u8| {
            st.sound_history[g as usize].get(slug) != wanted.get(slug)
                && self.bank.effect_generation_read(slug, g)
        };
        let in_match = |slug: &String| {
            st.local_hero_slug.as_ref() == Some(slug)
                || st.peers_by_hero.contains_key(slug)
                || st.roster_names_by_hero.contains_key(slug)
        };
        std::iter::once(cur).chain(order).min_by_key(|&g| {
            let stale: Vec<_> = self.catalog.heroes.keys().filter(|slug| conflicts(slug, g)).collect();
            (stale.iter().filter(|slug| in_match(slug)).count(), stale.len())
        }).unwrap_or(cur)
    }

    fn record_sound(&self, st: &mut MutableState, g: u8, mut wanted: BTreeMap<String, String>) {
        st.sound_gen_epoch = st.sound_gen_epoch.wrapping_add(1);
        st.sound_gen = g;
        let held = &mut st.sound_history[g as usize];
        for slug in self.catalog.heroes.keys() {
            if self.bank.effect_generation_read(slug, g) {
                wanted.remove(slug);
                if let Some(old) = held.get(slug) {
                    wanted.insert(slug.clone(), old.clone());
                }
            }
        }
        *held = wanted;
    }

    fn advance_sound_gen(&self, st: &mut MutableState) {
        let wanted = self.audio_selection(st);
        let target = self.sound_target(st, &wanted);
        self.record_sound(st, target, wanted);
    }
}

fn normalize_hero_slug(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("hero_")
        && !rest.is_empty()
        && !rest.bytes().all(|b| b.is_ascii_digit())
    {
        return rest.to_string();
    }
    lower
}
