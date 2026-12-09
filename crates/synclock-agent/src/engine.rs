//! Core Synclock engine: coordinates the 46-hero virtual VPK, Solo Live Switcher,
//! Multiplayer Match Sync, LRU blob cache, and live Panorama UI state snapshots.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use synclock_safety::audio_cdr::disarm_vsnd_bytes;
use synclock_safety::validator::{SafetyPolicy, sanitize_display_text, validate_hero_files};
use synclock_vfs::layout::{HeroActiveState, VirtualVpkBank};
use synclock_vrf::hero_catalog::{HeroCatalog, HeroInfo};
use synclock_vrf::remap::{
    HeroRootPaths, SLOT_SFX_LG_SIZE, SLOT_SFX_SM_SIZE, SLOT_VO_LG_SIZE, SLOT_VO_SM_SIZE,
    remap_hero_mod,
};
use synclock_vrf::sound_switch::{
    EIGHT_TRACK_SOUNDSTACK_PATH, HeroSoundSlotPlan, build_convar_8track_soundstack,
};
use synclock_vrf::vpk::{MAX_UNTRUSTED_VPK_BYTES, VpkArchive};
use tokio::sync::broadcast;

use crate::config::{
    BridgeStateSnapshot, HeroModDescriptor, PeerStateWire, RosterPlayerReport, SettingsPatch,
    SynclockSettings, UiCommand, UiGlobalPackEntry, UiLocalHeroEntry, UiMatchState, UiPeerEntry,
};
use crate::identity::{DeviceIdentity, sha256_hex};
use crate::library::LocalModLibrary;
use crate::{Error, Result};

pub const NUM_ROTATING_GENS: u8 = 4;

/// Side-effect requested by `SynclockEngine::handle_ui_command` for the async bridge/sync runtime.
#[derive(Debug, Clone)]
pub enum UiCommandEffect {
    None,
    FlagMod {
        slice_sha256: String,
        reason: String,
    },
    FetchTrustedPeers(Vec<(String, HeroModDescriptor)>),
    SyncHeroLoadout(String),
    SyncAllLocalLoadouts,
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
            (Some(s), None) => Some(if s.has_audio {
                format!("{}+vanilla-audio", s.slice_sha256)
            } else {
                s.slice_sha256.clone()
            }),
            (None, Some(a)) => Some(if a.has_visuals {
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
}

#[derive(Debug, Clone)]
struct ActivePeerRecord {
    peer_id: String,
    hero_slug: String,
    player_name: String,
    descriptor: HeroModDescriptor,
    status: String,
    missed_window: bool,
    cached_vpk_path: Option<PathBuf>,
}

struct MutableState {
    settings: SynclockSettings,
    library: LocalModLibrary,
    mount_mode: Option<String>,
    /// Current global sound generation index (`0..3`), sent to Panorama for `citadel_fake_number_of_games_played`.
    sound_gen: u8,
    /// Per-hero model rotating generation counter (`0..3`) so consecutive swaps never hit stale refs.
    model_gen: HashMap<String, u8>,
    /// Current match state.
    in_match: bool,
    match_id: Option<String>,
    local_hero_slug: Option<String>,
    /// Current loaded map name from `console.log` (e.g. `"dl_hideout"`, `"new_player_basics"`, `"start"`).
    current_map: Option<String>,
    /// True only when connected to a local solo listen server (`127.0.0.1` / `Spawn Server`), never remote party/match.
    is_local_server: bool,
    /// True after a local 3D skin change until the next map load applies it.
    pending_skin_reload: bool,
    roster_names_by_hero: HashMap<String, String>,
    /// Confirmed hero slugs received from peers via `MatchRoom` (`peer_id -> hero_slug`).
    peer_confirmed_heroes: HashMap<String, String>,
    /// Active peers mapped by `hero_slug` -> `ActivePeerRecord`.
    peers_by_hero: BTreeMap<String, ActivePeerRecord>,
    /// Remote descriptors resolved/uploaded for our own local mods (`slice_sha256 -> HeroModDescriptor`).
    published_local_descriptors: HashMap<String, HeroModDescriptor>,
}

pub struct SynclockEngine {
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
    ui_tx: broadcast::Sender<String>,
    hero_confirmed_tx: broadcast::Sender<String>,
}

impl SynclockEngine {
    /// Initializes the full 46-hero Synclock engine:
    /// 1. Loads `HeroCatalog` from stock `scripts/heroes.vdata_c`.
    /// 2. Patches `soundstack_citadel_8track_parameters.vsndstck_c` and builds lazy multi-gen
    ///    `soundevents/hero/*.vsndevts_c` for every hero.
    /// 3. Embeds any compiled Panorama UI files (`static_ui_files`) inline in `pak01_dir.vpk`.
    /// 4. Builds `VirtualVpkBank` with zero eager `.vmdl_c`/`.vsnd_c` RAM bloat.
    /// 5. Scans `addons/` + `library/` and activates initial solo loadouts.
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
        let mut settings = SynclockSettings::load_or_default(&config_path);
        let policy = SafetyPolicy::default();

        // Crash Sentinel recovery: if `active_peers.json` remained from an unclean crash while
        // peer mods were mounted, automatically quarantine those hashes locally so a crasher
        // skin/audio slice can never trap the user in a crash loop.
        std::fs::create_dir_all(&cache_dir)?;
        let sentinel_path = cache_dir.join("active_peers.json");
        if sentinel_path.exists() {
            if let Ok(raw) = std::fs::read_to_string(&sentinel_path)
                && let Ok(crashed_hashes) = serde_json::from_str::<Vec<String>>(&raw)
                && !crashed_hashes.is_empty()
            {
                let mut newly_quarantined = 0usize;
                for h in crashed_hashes {
                    if settings.quarantined_hashes.insert(h) {
                        newly_quarantined += 1;
                    }
                }
                if newly_quarantined > 0 {
                    let _ = settings.save(&config_path);
                    eprintln!(
                        "[synclock-sentinel] auto-quarantined {newly_quarantined} peer slice(s) after unclean exit"
                    );
                }
            }
            let _ = std::fs::remove_file(&sentinel_path);
        }

        // Patch 8track ConVar soundstack once.
        let patched_8track = build_convar_8track_soundstack(&stock)?;
        static_inline_files.insert(EIGHT_TRACK_SOUNDSTACK_PATH.to_string(), patched_8track);

        // Build lazy multi-gen soundevent plans for every playable hero.
        let mut sound_plans = BTreeMap::new();
        let mut extra_vanilla_fallbacks = HashMap::new();
        let mut hero_roots = Vec::with_capacity(catalog.heroes.len());

        for (slug, info) in &catalog.heroes {
            if let Some(se_path) = &info.roots.hero_soundevents_c
                && let Ok(plan) =
                    HeroSoundSlotPlan::build_lazy(&stock, slug, se_path, NUM_ROTATING_GENS)
            {
                static_inline_files.insert(
                    plan.soundevents_path_c.clone(),
                    plan.compiled_soundevents.clone(),
                );
                extra_vanilla_fallbacks.insert(
                    slug.clone(),
                    plan.lazy_vanilla_fallback_map(NUM_ROTATING_GENS),
                );
                sound_plans.insert(slug.clone(), plan);
            }
            hero_roots.push(info.roots.clone());
        }

        let bank = Arc::new(VirtualVpkBank::build_with_options(
            Arc::clone(&stock),
            &hero_roots,
            &static_inline_files,
            &extra_vanilla_fallbacks,
            NUM_ROTATING_GENS,
            verbose_reads,
        )?);

        let library = LocalModLibrary::scan(
            &stock,
            &catalog,
            &sound_plans,
            addons_dir,
            library_dir,
            &policy,
        )?;

        std::fs::create_dir_all(&cache_dir)?;
        let (ui_tx, _) = broadcast::channel(64);
        let (hero_confirmed_tx, _) = broadcast::channel(32);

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
                settings,
                library,
                mount_mode: None,
                sound_gen: 0,
                model_gen: HashMap::new(),
                in_match: false,
                match_id: None,
                local_hero_slug: None,
                current_map: None,
                is_local_server: false,
                pending_skin_reload: false,
                roster_names_by_hero: HashMap::new(),
                peer_confirmed_heroes: HashMap::new(),
                peers_by_hero: BTreeMap::new(),
                published_local_descriptors: HashMap::new(),
            }),
            ui_tx,
            hero_confirmed_tx,
        });

        // Apply initial solo loadouts to VirtualVpkBank.
        engine.reapply_all_local_loadouts();
        Ok(engine)
    }

    pub fn subscribe_ui(&self) -> broadcast::Receiver<String> {
        self.ui_tx.subscribe()
    }

    pub fn subscribe_hero_confirmed(&self) -> broadcast::Receiver<String> {
        self.hero_confirmed_tx.subscribe()
    }

    pub fn set_mount_mode(&self, mode: impl Into<String>) {
        self.state.write().unwrap().mount_mode = Some(mode.into());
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

    /// Re-scans `addons_dir` and `library_dir` live without restarting Deadlock,
    /// replaces the cached local library, re-applies local loadouts, and pushes a new UI snapshot.
    /// Returns the total number of discovered hero mod entries.
    pub fn rescan_local_library(&self) -> Result<usize> {
        let new_library = LocalModLibrary::scan(
            &self.stock,
            &self.catalog,
            &self.sound_plans,
            &self.addons_dir,
            &self.library_dir,
            &self.policy,
        )?;
        let total_mods: usize = new_library.by_hero.values().map(Vec::len).sum();
        {
            let mut st = self.state.write().unwrap();
            let prev_skins: HashMap<String, Option<String>> = self
                .catalog
                .heroes
                .keys()
                .map(|slug| (slug.clone(), resolve_selected_skin_id(&st, slug)))
                .collect();
            let prev_audios: HashMap<String, Option<String>> = self
                .catalog
                .heroes
                .keys()
                .map(|slug| (slug.clone(), resolve_selected_audio_id(&st, slug)))
                .collect();

            st.library = new_library;

            let mut audio_changed = false;
            for slug in self.catalog.heroes.keys() {
                let next_skin = resolve_selected_skin_id(&st, slug);
                if prev_skins.get(slug) != Some(&next_skin) {
                    let g = st.model_gen.entry(slug.clone()).or_insert(0);
                    *g = (*g + 1) % NUM_ROTATING_GENS;
                }
                let next_audio = resolve_selected_audio_id(&st, slug);
                if prev_audios.get(slug) != Some(&next_audio) {
                    audio_changed = true;
                }
            }
            if audio_changed {
                st.sound_gen = (st.sound_gen + 1) % NUM_ROTATING_GENS;
            }
        }
        self.reapply_all_local_loadouts();
        self.broadcast_snapshot();
        Ok(total_mods)
    }

    pub fn settings(&self) -> SynclockSettings {
        self.state.read().unwrap().settings.clone()
    }

    pub fn snapshot(&self) -> BridgeStateSnapshot {
        let st = self.state.read().unwrap();
        let mut local_heroes = Vec::new();

        for (slug, info) in &self.catalog.heroes {
            let mods = st.library.by_hero.get(slug);
            let installed_mods = mods
                .map(|list| list.iter().map(|m| m.to_ui()).collect())
                .unwrap_or_default();
            let active_skin_mod_id = resolve_selected_skin_id(&st, slug);
            let active_audio_mod_id = resolve_selected_audio_id(&st, slug);
            let active_mod_id = active_skin_mod_id
                .clone()
                .or_else(|| active_audio_mod_id.clone());
            local_heroes.push(UiLocalHeroEntry {
                slug: slug.clone(),
                hero_id: info.hero_id,
                display_name: info.display_name.clone(),
                portrait_image: info.portrait_image.clone(),
                installed_mods,
                active_mod_id,
                active_skin_mod_id,
                active_audio_mod_id,
                share_enabled: st.settings.is_hero_shared(slug),
                prefer_local: st.settings.prefers_local_for(slug),
            });
        }

        let peers = st
            .peers_by_hero
            .values()
            .map(|p| UiPeerEntry {
                peer_id: p.peer_id.clone(),
                hero_slug: p.hero_slug.clone(),
                player_name: p.player_name.clone(),
                mod_name: p.descriptor.display_name.clone(),
                slice_sha256: p.descriptor.slice_sha256.clone(),
                status: p.status.clone(),
                hidden: st.settings.hidden_peers.contains(&p.peer_id),
                muted: st.settings.muted_peers.contains(&p.peer_id),
                trusted: st.settings.trusted_peers.contains(&p.peer_id),
                nsfw: p.descriptor.nsfw,
                missed_window: p.missed_window,
            })
            .collect();

        let hero_id_map: BTreeMap<u32, String> = self
            .catalog
            .by_id
            .iter()
            .map(|(&id, slug)| (id, slug.clone()))
            .collect();

        let global_packs: Vec<UiGlobalPackEntry> = st
            .library
            .universal_packs
            .iter()
            .map(|pack| {
                let mut active_hero_count = 0usize;
                let mut active_skin_count = 0usize;
                let mut active_audio_count = 0usize;
                for (slug, mod_id) in &pack.hero_mods {
                    let skin_on =
                        resolve_selected_skin_id(&st, slug).as_deref() == Some(mod_id.as_str());
                    let audio_on =
                        resolve_selected_audio_id(&st, slug).as_deref() == Some(mod_id.as_str());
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
                UiGlobalPackEntry {
                    pack_id: pack.pack_id.clone(),
                    name: pack.display_name.clone(),
                    hero_count: pack.hero_mods.len(),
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

        let can_quick_reload_skin = !st.in_match
            && st.is_local_server
            && matches!(
                st.current_map.as_deref(),
                Some("dl_hideout" | "new_player_basics" | "hero_testing")
            );

        BridgeStateSnapshot {
            connected: true,
            device_id: self.identity.device_id.clone(),
            sound_gen: st.sound_gen,
            mount_mode: st.mount_mode.clone(),
            settings: st.settings.clone(),
            local_heroes,
            global_packs,
            match_state: UiMatchState {
                in_match: st.in_match,
                match_id: st.match_id.clone(),
                local_hero_slug: st.local_hero_slug.clone(),
                current_map: st.current_map.clone(),
                can_quick_reload_skin,
                pending_skin_reload: st.pending_skin_reload,
                peers,
            },
            hero_id_map,
        }
    }

    pub fn broadcast_snapshot(&self) {
        if let Ok(json) = serde_json::to_string(&serde_json::json!({
            "type": "state_snapshot",
            "data": self.snapshot()
        })) {
            let _ = self.ui_tx.send(json);
        }
    }

    /// Registers a published/resolved descriptor (from GameBanana or R2) for one of our local slices.
    pub fn register_published_descriptor(&self, slice_sha256: String, desc: HeroModDescriptor) {
        let mut st = self.state.write().unwrap();
        st.published_local_descriptors.insert(slice_sha256, desc);
    }

    /// Returns active shareable local loadouts (`hero_slug -> ActiveLocalHeroLoadout`)
    /// so `SyncClient` can resolve/upload single or combined Skin+SFX hero slices.
    pub fn active_shareable_loadouts(&self) -> BTreeMap<String, ActiveLocalHeroLoadout> {
        let st = self.state.read().unwrap();
        let mut out = BTreeMap::new();
        if !st.settings.enabled {
            return out;
        }
        for slug in st.library.by_hero.keys() {
            if !st.settings.is_hero_shared(slug) {
                continue;
            }
            let skin = resolve_selected_skin_id(&st, slug)
                .as_deref()
                .and_then(|id| st.library.find_mod(slug, id).cloned())
                .filter(|m| m.skin_safety_ok && !m.corrupt && m.has_visuals);
            let audio = resolve_selected_audio_id(&st, slug)
                .as_deref()
                .and_then(|id| st.library.find_mod(slug, id).cloned())
                .filter(|m| m.audio_safety_ok && !m.corrupt && m.has_audio);
            let byte_size = match (&skin, &audio) {
                (Some(s), Some(a)) if s.id != a.id => s.slice_byte_size.saturating_add(a.slice_byte_size),
                (Some(m), _) | (_, Some(m)) => m.slice_byte_size,
                (None, None) => 0,
            };
            if (skin.is_some() || audio.is_some()) && byte_size <= MAX_UNTRUSTED_VPK_BYTES as u64 {
                out.insert(slug.clone(), ActiveLocalHeroLoadout { skin, audio });
            }
        }
        out
    }

    /// Returns local shareable mods (for sending in match-room `JOIN`).
    pub fn shareable_local_mods(&self) -> (Vec<String>, BTreeMap<String, HeroModDescriptor>) {
        let st = self.state.read().unwrap();
        let mut roster = Vec::new();
        let mut out = BTreeMap::new();
        if !st.settings.enabled {
            return (roster, out);
        }
        for slug in st.library.by_hero.keys() {
            if !st.settings.is_hero_shared(slug) {
                continue;
            }
            let skin = resolve_selected_skin_id(&st, slug)
                .as_deref()
                .and_then(|id| st.library.find_mod(slug, id).cloned())
                .filter(|m| m.skin_safety_ok && !m.corrupt && m.has_visuals);
            let audio = resolve_selected_audio_id(&st, slug)
                .as_deref()
                .and_then(|id| st.library.find_mod(slug, id).cloned())
                .filter(|m| m.audio_safety_ok && !m.corrupt && m.has_audio);
            let loadout = ActiveLocalHeroLoadout { skin, audio };
            let Some(key) = loadout.slice_key() else {
                continue;
            };
            if let Some(pub_desc) = st.published_local_descriptors.get(&key) {
                if pub_desc.byte_size <= MAX_UNTRUSTED_VPK_BYTES as u64 {
                    roster.push(slug.clone());
                    out.insert(slug.clone(), pub_desc.clone());
                }
                continue;
            }
            let primary = loadout.skin.as_ref().or(loadout.audio.as_ref()).unwrap();
            let byte_size = match (&loadout.skin, &loadout.audio) {
                (Some(s), Some(a)) if s.id != a.id => s.slice_byte_size.saturating_add(a.slice_byte_size),
                _ => primary.slice_byte_size,
            };
            let display_name = loadout.display_name();
            if byte_size > MAX_UNTRUSTED_VPK_BYTES as u64
                || primary.slice_sha256.len() != 64
                || display_name.trim().is_empty()
            {
                continue;
            }
            let nsfw = loadout.skin.as_ref().is_some_and(|m| m.nsfw)
                || loadout.audio.as_ref().is_some_and(|m| m.nsfw);
            roster.push(slug.clone());
            out.insert(
                slug.clone(),
                HeroModDescriptor {
                    hero_slug: slug.clone(),
                    slice_sha256: primary.slice_sha256.clone(),
                    source: "r2".into(),
                    gb_mod_id: None,
                    gb_file_id: None,
                    download_url: Some(format!(
                        "{}/v1/slices/{}",
                        st.settings.server_url.trim_end_matches('/'),
                        primary.slice_sha256
                    )),
                    display_name,
                    byte_size,
                    has_visuals: loadout.skin.is_some(),
                    has_audio: loadout.audio.is_some(),
                    nsfw,
                    verified_sfw: false,
                },
            );
        }
        (roster, out)
    }

    pub fn local_library_snapshot(&self) -> LocalModLibrary {
        self.state.read().unwrap().library.clone()
    }

    /// Handles a command from the Panorama Escape menu UI.
    pub fn handle_ui_command(&self, cmd: UiCommand) -> Result<UiCommandEffect> {
        match cmd {
            UiCommand::RequestState => {
                self.broadcast_snapshot();
                Ok(UiCommandEffect::None)
            }
            UiCommand::RescanLibrary => {
                self.rescan_local_library()?;
                Ok(UiCommandEffect::SyncAllLocalLoadouts)
            }
            UiCommand::SelectLocalMod {
                hero_slug,
                mod_id,
                slot,
            } => {
                self.select_local_mod_slot(&hero_slug, mod_id, slot.as_deref())?;
                self.broadcast_snapshot();
                Ok(UiCommandEffect::SyncHeroLoadout(hero_slug))
            }
            UiCommand::SelectGlobalPack {
                pack_id,
                enabled,
                slot,
            } => {
                self.select_global_pack(&pack_id, enabled, slot.as_deref())?;
                self.broadcast_snapshot();
                Ok(UiCommandEffect::SyncAllLocalLoadouts)
            }
            UiCommand::SetPeerOverride {
                peer_id,
                hidden,
                muted,
                trusted,
            } => {
                let to_fetch = self.apply_peer_override(&peer_id, hidden, muted, trusted)?;
                self.broadcast_snapshot();
                if to_fetch.is_empty() {
                    Ok(UiCommandEffect::None)
                } else {
                    Ok(UiCommandEffect::FetchTrustedPeers(to_fetch))
                }
            }
            UiCommand::FlagMod {
                slice_sha256,
                reason,
            } => Ok(UiCommandEffect::FlagMod {
                slice_sha256,
                reason,
            }),
            UiCommand::UpdateSettings { patch } => {
                self.apply_settings_patch(patch)?;
                self.broadcast_snapshot();
                Ok(UiCommandEffect::None)
            }
            UiCommand::ReportRoster {
                local_hero_slug,
                players,
            } => {
                self.apply_roster_report(local_hero_slug, players);
                self.broadcast_snapshot();
                Ok(UiCommandEffect::None)
            }
        }
    }

    /// Solo Live No-Restart Switcher: immediately flips `hero_slug` to `mod_id` (`None` = vanilla)
    /// across both slots (convenience wrapper over `select_local_mod_slot`).
    pub fn select_local_mod(&self, hero_slug: &str, mod_id: Option<String>) -> Result<()> {
        self.select_local_mod_slot(hero_slug, mod_id, None)
    }

    /// Toggles a multi-hero universal pack (`pack_id`) on or off across every hero it covers
    /// in a single atomic operation (advancing `sound_gen` once when any audio slot changes).
    /// Disabling is non-destructive: heroes using a *different* mod stay untouched.
    pub fn select_global_pack(
        &self,
        pack_id: &str,
        enabled: bool,
        slot: Option<&str>,
    ) -> Result<usize> {
        let (affected_heroes, new_sound_gen) = {
            let mut st = self.state.write().unwrap();
            let Some(pack) = st.library.find_universal_pack(pack_id).cloned() else {
                return Err(Error::InvalidConfig(format!(
                    "Unknown universal pack: {pack_id}"
                )));
            };

            let normalized_slot = slot.unwrap_or("both").to_ascii_lowercase();
            let want_skin = match normalized_slot.as_str() {
                "skin" => pack.has_visuals,
                "audio" => false,
                _ => pack.has_visuals,
            };
            let want_audio = match normalized_slot.as_str() {
                "skin" => false,
                "audio" => pack.has_audio,
                _ => pack.has_audio,
            };

            let mut affected: Vec<String> = Vec::new();
            let mut any_skin_changed = false;
            let mut any_audio_changed = false;

            for (hero_slug, mod_id) in &pack.hero_mods {
                let Some(local_mod) = st.library.find_mod(hero_slug, mod_id).cloned() else {
                    continue;
                };
                let mut hero_changed = false;

                if want_skin && local_mod.has_visuals {
                    if enabled {
                        let cur = resolve_selected_skin_id(&st, hero_slug);
                        st.settings
                            .local_selected_skin
                            .insert(hero_slug.clone(), Some(mod_id.clone()));
                        if cur.as_deref() != Some(mod_id.as_str()) {
                            let g = st.model_gen.entry(hero_slug.clone()).or_insert(0);
                            *g = (*g + 1) % NUM_ROTATING_GENS;
                            any_skin_changed = true;
                            hero_changed = true;
                        }
                    } else if resolve_selected_skin_id(&st, hero_slug).as_deref()
                        == Some(mod_id.as_str())
                    {
                        st.settings
                            .local_selected_skin
                            .insert(hero_slug.clone(), None);
                        let g = st.model_gen.entry(hero_slug.clone()).or_insert(0);
                        *g = (*g + 1) % NUM_ROTATING_GENS;
                        any_skin_changed = true;
                        hero_changed = true;
                    }
                }

                if want_audio && local_mod.has_audio {
                    if enabled {
                        let cur = resolve_selected_audio_id(&st, hero_slug);
                        st.settings
                            .local_selected_audio
                            .insert(hero_slug.clone(), Some(mod_id.clone()));
                        if cur.as_deref() != Some(mod_id.as_str()) {
                            any_audio_changed = true;
                            hero_changed = true;
                        }
                    } else if resolve_selected_audio_id(&st, hero_slug).as_deref()
                        == Some(mod_id.as_str())
                    {
                        st.settings
                            .local_selected_audio
                            .insert(hero_slug.clone(), None);
                        any_audio_changed = true;
                        hero_changed = true;
                    }
                }

                if hero_changed {
                    affected.push(hero_slug.clone());
                }
            }

            if any_skin_changed {
                st.pending_skin_reload = true;
            }
            if any_audio_changed {
                st.sound_gen = (st.sound_gen + 1) % NUM_ROTATING_GENS;
            }
            let _ = st.settings.save(&self.config_path);
            (affected, st.sound_gen)
        };

        for hero_slug in &affected_heroes {
            let _ = self.reapply_hero_effective_state(hero_slug, new_sound_gen);
        }

        Ok(affected_heroes.len())
    }

    /// Solo Live No-Restart Switcher with independent Skin (`"skin"`) and Audio (`"audio"`) slots.
    pub fn select_local_mod_slot(
        &self,
        hero_slug: &str,
        mod_id: Option<String>,
        slot: Option<&str>,
    ) -> Result<()> {
        let (skin_arc, audio_arc, label, bumped_sound, new_sound_gen, model_gen) = {
            let mut st = self.state.write().unwrap();

            let normalized_slot = slot.unwrap_or("both").to_ascii_lowercase();
            let picked = mod_id
                .as_deref()
                .and_then(|id| st.library.find_mod(hero_slug, id).cloned());
            if let Some(ref m) = picked
                && m.corrupt
            {
                return Err(Error::InvalidConfig(
                    m.safety_reason
                        .clone()
                        .unwrap_or_else(|| "Corrupt or unreadable mod file".into()),
                ));
            }

            let (touch_skin, touch_audio) = match normalized_slot.as_str() {
                "skin" => (true, false),
                "audio" => (false, true),
                _ => match (&mod_id, &picked) {
                    (None, _) => (true, true),
                    (Some(_), Some(m)) => (m.has_visuals, m.has_audio),
                    (Some(_), None) => (true, true),
                },
            };

            let prev_skin_id = resolve_selected_skin_id(&st, hero_slug);

            if touch_skin {
                st.settings
                    .local_selected_skin
                    .insert(hero_slug.to_string(), mod_id.clone());
            }
            if touch_audio {
                st.settings
                    .local_selected_audio
                    .insert(hero_slug.to_string(), mod_id.clone());
            }
            if touch_skin && touch_audio {
                st.settings
                    .local_selected_mod
                    .insert(hero_slug.to_string(), mod_id.clone());
            }
            let _ = st.settings.save(&self.config_path);

            let new_skin_id = resolve_selected_skin_id(&st, hero_slug);
            if touch_skin && prev_skin_id != new_skin_id {
                st.pending_skin_reload = true;
            }

            let m_gen = if touch_skin {
                let g = st.model_gen.entry(hero_slug.to_string()).or_insert(0);
                *g = (*g + 1) % NUM_ROTATING_GENS;
                *g
            } else {
                *st.model_gen.get(hero_slug).unwrap_or(&0)
            };

            let bumped_sound = if touch_audio {
                st.sound_gen = (st.sound_gen + 1) % NUM_ROTATING_GENS;
                true
            } else {
                false
            };

            let active_skin = resolve_selected_skin_id(&st, hero_slug)
                .as_deref()
                .and_then(|id| st.library.find_mod(hero_slug, id).cloned())
                .filter(|m| !m.corrupt && m.has_visuals);
            let active_audio = resolve_selected_audio_id(&st, hero_slug)
                .as_deref()
                .and_then(|id| st.library.find_mod(hero_slug, id).cloned())
                .filter(|m| !m.corrupt && m.has_audio);

            let skin_arc = active_skin
                .as_ref()
                .and_then(|m| st.library.archives.get(&m.source_vpk_path).cloned());
            let audio_arc = active_audio
                .as_ref()
                .and_then(|m| st.library.archives.get(&m.source_vpk_path).cloned());
            let label = ActiveLocalHeroLoadout {
                skin: active_skin,
                audio: active_audio,
            }
            .display_name();

            (skin_arc, audio_arc, label, bumped_sound, st.sound_gen, m_gen)
        };

        self.apply_hero_vpks(
            hero_slug,
            skin_arc.as_deref(),
            audio_arc.as_deref(),
            &label,
            model_gen,
            new_sound_gen,
        )?;

        // When global `sound_gen` rotates (0..3), also populate `new_sound_gen` for any other
        // heroes that have active audio mods so switching one hero never mutes another hero's SFX.
        if bumped_sound {
            let other_slugs: Vec<String> = self
                .catalog
                .heroes
                .keys()
                .filter(|s| s.as_str() != hero_slug)
                .cloned()
                .collect();
            for other in other_slugs {
                let _ = self.reapply_hero_effective_state(&other, new_sound_gen);
            }
        }
        Ok(())
    }

    fn apply_peer_override(
        &self,
        peer_id: &str,
        hidden: Option<bool>,
        muted: Option<bool>,
        trusted: Option<bool>,
    ) -> Result<Vec<(String, HeroModDescriptor)>> {
        let mut affected_heroes = Vec::new();
        let mut to_fetch = Vec::new();
        let new_sound_gen = {
            let mut st = self.state.write().unwrap();
            if let Some(h) = hidden {
                if h {
                    st.settings.hidden_peers.insert(peer_id.to_string());
                } else {
                    st.settings.hidden_peers.remove(peer_id);
                }
            }
            if let Some(m) = muted {
                if m {
                    st.settings.muted_peers.insert(peer_id.to_string());
                } else {
                    st.settings.muted_peers.remove(peer_id);
                }
            }
            if let Some(t) = trusted {
                if t {
                    st.settings.trusted_peers.insert(peer_id.to_string());
                } else {
                    st.settings.trusted_peers.remove(peer_id);
                }
            }
            let _ = st.settings.save(&self.config_path);

            if muted.is_some() {
                st.sound_gen = (st.sound_gen + 1) % NUM_ROTATING_GENS;
            }
            let is_hidden = st.settings.hidden_peers.contains(peer_id);
            let is_trusted_peer = st.settings.trusted_peers.contains(peer_id);
            let allow_strangers = st.settings.allow_stranger_uploads;
            let hide_nsfw = st.settings.hide_nsfw;
            let streamer_sfw = st.settings.streamer_sfw_only;
            let quarantined = st.settings.quarantined_hashes.clone();
            let prefer_local_map = st.settings.per_hero_prefer_local.clone();

            for (slug, peer) in &mut st.peers_by_hero {
                if peer.peer_id == peer_id {
                    let allowed_src =
                        peer.descriptor.source == "gamebanana" || allow_strangers || is_trusted_peer;
                    let blocked_other = quarantined.contains(&peer.descriptor.slice_sha256)
                        || *prefer_local_map.get(slug).unwrap_or(&false)
                        || (streamer_sfw && !peer.descriptor.verified_sfw)
                        || (hide_nsfw && peer.descriptor.nsfw);
                    if is_hidden {
                        peer.status = "Hidden".into();
                    } else if !allowed_src {
                        peer.status = "Blocked: Unverified Upload".into();
                    } else if !blocked_other {
                        if peer.cached_vpk_path.is_some() {
                            peer.status = "Loaded".into();
                        } else if trusted == Some(true) {
                            peer.status = "Downloading".into();
                            to_fetch.push((slug.clone(), peer.descriptor.clone()));
                        }
                    }
                    affected_heroes.push(slug.clone());
                }
            }
            st.sound_gen
        };

        // Re-apply affected hero slots immediately (muting SFX live mid-match via `new_sound_gen`!).
        for slug in affected_heroes {
            let _ = self.reapply_hero_effective_state(&slug, new_sound_gen);
        }
        self.update_crash_sentinel();
        Ok(to_fetch)
    }

    fn apply_settings_patch(&self, patch: SettingsPatch) -> Result<()> {
        let new_sound_gen = {
            let mut st = self.state.write().unwrap();
            if let Some(v) = patch.enabled {
                st.settings.enabled = v;
            }
            if let Some(v) = patch.hide_nsfw {
                st.settings.hide_nsfw = v;
            }
            if let Some(v) = patch.streamer_sfw_only {
                st.settings.streamer_sfw_only = v;
            }
            if let Some(v) = patch.allow_stranger_uploads {
                st.settings.allow_stranger_uploads = v;
            }
            if let Some(v) = patch.vanilla_when_peer_unmodded {
                st.settings.vanilla_when_peer_unmodded = v;
            }
            if let Some(v) = patch.max_download_wait_ms {
                st.settings.max_download_wait_ms = v.clamp(1000, 10000);
            }
            if let Some(v) = patch.cache_cap_mb {
                st.settings.cache_cap_mb = v.clamp(256, 32768);
            }
            if let Some(map) = patch.per_hero_share {
                for (k, v) in map {
                    st.settings.per_hero_share.insert(k, v);
                }
            }
            if let Some(map) = patch.per_hero_prefer_local {
                for (k, v) in map {
                    st.settings.per_hero_prefer_local.insert(k, v);
                }
            }
            let _ = st.settings.save(&self.config_path);
            st.sound_gen = (st.sound_gen + 1) % NUM_ROTATING_GENS;
            st.sound_gen
        };

        let slugs: Vec<String> = self.catalog.heroes.keys().cloned().collect();
        for slug in slugs {
            let _ = self.reapply_hero_effective_state(&slug, new_sound_gen);
        }
        Ok(())
    }

    fn apply_roster_report(
        &self,
        local_hero_slug: Option<String>,
        players: Vec<RosterPlayerReport>,
    ) {
        let mut confirmed_to_broadcast: Option<String> = None;
        {
            let mut st = self.state.write().unwrap();
            if let Some(lh) = local_hero_slug {
                let normalized = normalize_hero_slug(&lh);
                if !normalized.is_empty()
                    && st.local_hero_slug.as_deref() != Some(normalized.as_str())
                {
                    st.local_hero_slug = Some(normalized.clone());
                    confirmed_to_broadcast = Some(normalized);
                }
            }
            for p in players {
                let slug = normalize_hero_slug(&p.hero_slug);
                if slug.is_empty() {
                    continue;
                }
                let safe_name = sanitize_display_text(&p.player_name, 48);
                st.roster_names_by_hero
                    .insert(slug.clone(), safe_name.clone());
                if let Some(peer) = st.peers_by_hero.get_mut(&slug) {
                    peer.player_name = safe_name;
                }
            }
        }
        if let Some(slug) = confirmed_to_broadcast {
            let _ = self.hero_confirmed_tx.send(slug);
        }
    }

    /// Called when `console.log` prints `Lobby <lid> for Match <mid> created`.
    pub fn on_match_found(&self, match_id: String) -> Duration {
        let wait_ms = {
            let mut st = self.state.write().unwrap();
            st.in_match = true;
            st.is_local_server = false;
            st.pending_skin_reload = false;
            st.match_id = Some(match_id);
            st.local_hero_slug = None;
            st.peers_by_hero.clear();
            st.roster_names_by_hero.clear();
            st.peer_confirmed_heroes.clear();
            // Rotate sound generation once per match so every hero starts on fresh uncached audio slots.
            st.sound_gen = (st.sound_gen + 1) % NUM_ROTATING_GENS;
            st.settings.max_download_wait_ms
        };
        self.broadcast_snapshot();
        Duration::from_millis(wait_ms)
    }

    /// Called when `console.log` reports a map load (`Loading map "..."` or `[Client] Map: "..."`).
    pub fn on_map_loading(&self, map_name: &str) {
        {
            let mut st = self.state.write().unwrap();
            st.current_map = Some(map_name.to_string());
            st.pending_skin_reload = false;
        }
        self.broadcast_snapshot();
    }

    /// Called when `console.log` reports a local listen server spawn (`Spawn Server: <map>`).
    pub fn on_local_server_spawned(&self, map_name: &str) {
        {
            let mut st = self.state.write().unwrap();
            st.current_map = Some(map_name.to_string());
            st.is_local_server = !st.in_match;
            st.pending_skin_reload = false;
        }
        self.broadcast_snapshot();
    }

    /// Called when `console.log` reports connecting to a local (`127.0.0.1`) or remote (`=[A:1:...]`) server.
    pub fn on_server_connected(&self, is_local: bool) {
        {
            let mut st = self.state.write().unwrap();
            st.is_local_server = is_local && !st.in_match;
        }
        self.broadcast_snapshot();
    }

    /// Called when match ends or player returns to Hideout.
    pub fn on_match_ended(&self) {
        self.bank.clear_all_sync_gates();
        self.clear_crash_sentinel();
        {
            let mut st = self.state.write().unwrap();
            st.in_match = false;
            st.pending_skin_reload = false;
            st.match_id = None;
            st.local_hero_slug = None;
            st.roster_names_by_hero.clear();
            st.peer_confirmed_heroes.clear();
            st.peers_by_hero.clear();
        }
        self.reapply_all_local_loadouts();
        self.broadcast_snapshot();
    }

    /// Removes the active-peer crash sentinel breadcrumb on clean match end or shutdown.
    pub fn clear_crash_sentinel(&self) {
        let _ = std::fs::remove_file(self.cache_dir.join("active_peers.json"));
    }

    fn update_crash_sentinel(&self) {
        let active_hashes: Vec<String> = {
            let st = self.state.read().unwrap();
            st.peers_by_hero
                .values()
                .filter(|p| p.status == "Loaded")
                .map(|p| p.descriptor.slice_sha256.clone())
                .collect()
        };
        let path = self.cache_dir.join("active_peers.json");
        if active_hashes.is_empty() {
            let _ = std::fs::remove_file(&path);
        } else if let Ok(json) = serde_json::to_string(&active_hashes) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }

    /// Evaluates incoming `room_state` peers against trust/NSFW/streamer/prefer-local settings,
    /// returning the list of `(hero_slug, peer_id, HeroModDescriptor)` downloads needed immediately
    /// and registering bounded sync gates on `VirtualVpkBank` for each downloading hero.
    pub fn process_room_state(
        &self,
        peers: &[PeerStateWire],
        deadline: Instant,
    ) -> Vec<(String, String, HeroModDescriptor)> {
        let mut to_fetch = Vec::new();
        let mut reapply_stale = Vec::new();
        let sound_gen;
        {
            let mut st = self.state.write().unwrap();
            if !st.settings.enabled {
                return to_fetch;
            }
            sound_gen = st.sound_gen;

            for peer in peers {
                if peer.device_id == self.identity.device_id {
                    continue;
                }
                if let Some(ref confirmed) = peer.confirmed_hero {
                    st.peer_confirmed_heroes
                        .insert(peer.device_id.clone(), confirmed.clone());
                    // Drop any earlier speculative hero slots from this peer now that their hero is confirmed.
                    let stale_slugs: Vec<String> = st
                        .peers_by_hero
                        .iter()
                        .filter(|(s, rec)| {
                            rec.peer_id == peer.device_id && s.as_str() != confirmed.as_str()
                        })
                        .map(|(s, _)| s.clone())
                        .collect();
                    for stale in stale_slugs {
                        st.peers_by_hero.remove(&stale);
                        self.bank.complete_hero_sync(&stale);
                        reapply_stale.push(stale);
                    }
                }

                let target_heroes: Vec<&String> = if let Some(ref confirmed) = peer.confirmed_hero {
                    vec![confirmed]
                } else if !st.roster_names_by_hero.is_empty() {
                    peer.mods
                        .keys()
                        .filter(|slug| st.roster_names_by_hero.contains_key(*slug))
                        .collect()
                } else {
                    peer.mods.keys().collect()
                };

                for slug in target_heroes {
                    let Some(desc) = peer.mods.get(slug) else {
                        continue;
                    };
                    if st.local_hero_slug.as_deref() == Some(slug.as_str()) {
                        continue;
                    }
                    let mut desc = desc.clone();
                    desc.display_name = sanitize_display_text(&desc.display_name, 64);

                    let player_name = st
                        .roster_names_by_hero
                        .get(slug)
                        .cloned()
                        .unwrap_or_else(|| {
                            format!("Player {}", &peer.device_id[..6.min(peer.device_id.len())])
                        });

                    let is_trusted_source = desc.source == "gamebanana"
                        || st.settings.allow_stranger_uploads
                        || st.settings.trusted_peers.contains(&peer.device_id);

                    let blocked_reason = if st.settings.hidden_peers.contains(&peer.device_id) {
                        Some("Hidden")
                    } else if st.settings.quarantined_hashes.contains(&desc.slice_sha256) {
                        Some("Blocked: Crash Quarantine")
                    } else if st.settings.prefers_local_for(slug) {
                        Some("Prefer Local")
                    } else if st.settings.streamer_sfw_only && !desc.verified_sfw {
                        Some("Blocked: Streamer SFW")
                    } else if st.settings.hide_nsfw && desc.nsfw {
                        Some("Blocked: NSFW")
                    } else if !is_trusted_source {
                        Some("Blocked: Unverified Upload")
                    } else {
                        None
                    };

                    if let Some(reason) = blocked_reason {
                        st.peers_by_hero.insert(
                            slug.clone(),
                            ActivePeerRecord {
                                peer_id: peer.device_id.clone(),
                                hero_slug: slug.clone(),
                                player_name,
                                descriptor: desc.clone(),
                                status: reason.into(),
                                missed_window: false,
                                cached_vpk_path: None,
                            },
                        );
                        continue;
                    }

                    // Already loaded this exact peer slice on this hero: refresh name without re-downloading.
                    if let Some(existing) = st.peers_by_hero.get_mut(slug)
                        && existing.peer_id == peer.device_id
                        && existing.descriptor.slice_sha256 == desc.slice_sha256
                        && existing.status == "Loaded"
                    {
                        existing.player_name = player_name;
                        continue;
                    }

                    // Check disk cache first!
                    let cached = self.cached_blob_path(&desc.slice_sha256);
                    let already_cached = cached.exists();
                    st.peers_by_hero.insert(
                        slug.clone(),
                        ActivePeerRecord {
                            peer_id: peer.device_id.clone(),
                            hero_slug: slug.clone(),
                            player_name,
                            descriptor: desc.clone(),
                            status: if already_cached {
                                "Verifying".into()
                            } else {
                                "Downloading".into()
                            },
                            missed_window: false,
                            cached_vpk_path: if already_cached { Some(cached) } else { None },
                        },
                    );

                    self.bank.begin_hero_sync(slug, deadline);
                    to_fetch.push((slug.clone(), peer.device_id.clone(), desc.clone()));
                }
            }
        }
        if !reapply_stale.is_empty() {
            for stale in reapply_stale {
                let _ = self.reapply_hero_effective_state(&stale, sound_gen);
            }
            self.update_crash_sentinel();
        }
        self.broadcast_snapshot();
        to_fetch
    }

    pub fn cached_blob_path(&self, sha256: &str) -> PathBuf {
        self.cache_dir.join("blobs").join(format!("{sha256}.vpk"))
    }

    /// Saves verified downloaded bytes into the LRU blob cache, runs `synclock-safety` validation,
    /// applies the peer mod into `VirtualVpkBank`, and releases the hero's map-load wait gate.
    pub fn apply_downloaded_peer_mod(
        &self,
        hero_slug: &str,
        expected_sha256: &str,
        raw_vpk_bytes: &[u8],
    ) -> Result<bool> {
        let actual = sha256_hex(raw_vpk_bytes);
        if actual != expected_sha256 {
            self.mark_peer_status(hero_slug, "Blocked: Hash Mismatch", false);
            self.bank.complete_hero_sync(hero_slug);
            self.broadcast_snapshot();
            return Ok(false);
        }

        let blob_path = self.cached_blob_path(expected_sha256);
        if let Some(parent) = blob_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if !blob_path.exists() {
            let tmp = blob_path.with_extension("vpk.tmp");
            std::fs::write(&tmp, raw_vpk_bytes)?;
            std::fs::rename(&tmp, &blob_path)?;
        }
        self.enforce_cache_cap();

        let peer_vpk = match VpkArchive::open_untrusted_inline(&blob_path, MAX_UNTRUSTED_VPK_BYTES) {
            Ok(v) => v,
            Err(_) => {
                let _ = std::fs::remove_file(&blob_path);
                self.mark_peer_status(hero_slug, "Blocked: Corrupt VPK", false);
                self.bank.complete_hero_sync(hero_slug);
                self.broadcast_snapshot();
                return Ok(false);
            }
        };

        let Some(hero_info) = self.catalog.get(hero_slug) else {
            self.bank.complete_hero_sync(hero_slug);
            return Ok(false);
        };

        let (sound_gen, model_gen, allow_visuals, allow_audio) = {
            let mut st = self.state.write().unwrap();
            let mg = {
                let g = st.model_gen.entry(hero_slug.to_string()).or_insert(0);
                *g = (*g + 1) % NUM_ROTATING_GENS;
                *g
            };
            let (vis, aud) = st
                .peers_by_hero
                .get(hero_slug)
                .map(|p| {
                    (
                        !st.settings.hidden_peers.contains(&p.peer_id),
                        !st.settings.muted_peers.contains(&p.peer_id),
                    )
                })
                .unwrap_or((true, true));
            (st.sound_gen, mg, vis, aud)
        };

        // Run full deterministic binary safety check before exposing ANY bytes to Deadlock!
        let mut check_files = BTreeMap::new();
        let mut stock_sound_lookup = BTreeMap::new();
        let visual_roots = self.visual_roots_for(hero_info);
        let visual_bundle = if allow_visuals {
            remap_hero_mod(&self.stock, &peer_vpk, &visual_roots, model_gen).ok()
        } else {
            None
        };
        if let Some(ref b) = visual_bundle {
            check_files.extend(b.files.clone());
        }
        let audio_overrides = if allow_audio
            && let Some(plan) = self.sound_plans.get(hero_slug)
            && let Ok((files, _)) = plan.materialize_mod_overrides(sound_gen, &peer_vpk)
        {
            for (stock_logical, stem) in &plan.stock_to_slot_stem {
                let slot_p = format!("sounds/synclock/{hero_slug}/r{sound_gen}/{stem}_c");
                if files.contains_key(&slot_p) {
                    stock_sound_lookup.insert(slot_p, format!("{stock_logical}_c"));
                }
            }
            check_files.extend(files.clone());
            Some(files)
        } else {
            None
        };

        let stock_model = hero_info
            .roots
            .model_vmdl_c
            .as_deref()
            .and_then(|p| self.stock.read_entry(p).ok());
        let report = validate_hero_files(
            &self.policy,
            &check_files,
            stock_model.as_deref(),
            Some(&self.stock),
            Some(&stock_sound_lookup),
        );

        if !report.passed {
            self.mark_peer_status(hero_slug, "Blocked: Safety", false);
            self.bank.complete_hero_sync(hero_slug);
            self.broadcast_snapshot();
            return Ok(false);
        }

        // Apply verified peer files to virtual VPK, running Audio CDR (re-encoding untrusted
        // MP3 bitstreams to clean canonical PCM16 and stripping extraneous VRF blocks) first!
        let mut final_files = BTreeMap::new();
        if let Some(b) = visual_bundle {
            final_files.extend(b.files);
        }
        if let Some(a) = audio_overrides {
            let cdr_max_dur = self
                .policy
                .max_loop_audio_duration_secs
                .max(self.policy.max_audio_duration_secs);
            for (slot_path, raw_snd) in a {
                let max_slot = if slot_path.contains("sfx_lg_") {
                    SLOT_SFX_LG_SIZE as usize
                } else if slot_path.contains("vo_lg_") {
                    SLOT_VO_LG_SIZE as usize
                } else if slot_path.contains("vo_sm_") {
                    SLOT_VO_SM_SIZE as usize
                } else {
                    SLOT_SFX_SM_SIZE as usize
                };
                match disarm_vsnd_bytes(&raw_snd, max_slot, cdr_max_dur) {
                    Ok(clean_snd) if clean_snd.len() <= max_slot => {
                        final_files.insert(slot_path, clean_snd);
                    }
                    _ => {
                        self.mark_peer_status(hero_slug, "Blocked: Safety", false);
                        self.bank.complete_hero_sync(hero_slug);
                        self.broadcast_snapshot();
                        return Ok(false);
                    }
                }
            }
        }
        let label = format!("peer:{expected_sha256:.8}@r{sound_gen}");
        self.bank.set_hero_state(
            hero_slug,
            HeroActiveState::from_files(label, sound_gen, final_files),
        )?;

        let missed = self.bank.complete_hero_sync(hero_slug);
        {
            let mut st = self.state.write().unwrap();
            if let Some(peer) = st.peers_by_hero.get_mut(hero_slug) {
                peer.cached_vpk_path = Some(blob_path);
                peer.missed_window = missed;
                peer.status = if missed {
                    "Vanilla fallback".into()
                } else {
                    "Loaded".into()
                };
            }
        }
        self.update_crash_sentinel();
        self.broadcast_snapshot();
        Ok(true)
    }

    pub fn mark_peer_download_failed(&self, hero_slug: &str, reason: &str) {
        self.mark_peer_status(hero_slug, reason, true);
        self.bank.complete_hero_sync(hero_slug);
        self.broadcast_snapshot();
    }

    fn mark_peer_status(&self, hero_slug: &str, status: &str, missed: bool) {
        let mut st = self.state.write().unwrap();
        if let Some(peer) = st.peers_by_hero.get_mut(hero_slug) {
            peer.status = status.to_string();
            peer.missed_window = missed;
        }
    }

    fn reapply_all_local_loadouts(&self) {
        let (sound_gen, slugs): (u8, Vec<String>) = {
            let st = self.state.read().unwrap();
            (st.sound_gen, self.catalog.heroes.keys().cloned().collect())
        };
        for slug in slugs {
            let _ = self.reapply_hero_effective_state(&slug, sound_gen);
        }
    }

    fn reapply_hero_effective_state(&self, hero_slug: &str, sound_gen: u8) -> Result<()> {
        let (enabled, peer_info, local_skin_vpk, local_audio_vpk, local_label, model_gen) = {
            let st = self.state.read().unwrap();
            let mg = *st.model_gen.get(hero_slug).unwrap_or(&0);
            let p_info = st.peers_by_hero.get(hero_slug).map(|p| {
                let trusted_src = p.descriptor.source == "gamebanana"
                    || st.settings.allow_stranger_uploads
                    || st.settings.trusted_peers.contains(&p.peer_id);
                let unquarantined = !st
                    .settings
                    .quarantined_hashes
                    .contains(&p.descriptor.slice_sha256);
                (
                    p.cached_vpk_path.clone(),
                    p.descriptor.display_name.clone(),
                    unquarantined
                        && trusted_src
                        && !st.settings.hidden_peers.contains(&p.peer_id)
                        && !(st.settings.hide_nsfw && p.descriptor.nsfw)
                        && !(st.settings.streamer_sfw_only && !p.descriptor.verified_sfw)
                        && !st.settings.prefers_local_for(hero_slug),
                    unquarantined && trusted_src && !st.settings.muted_peers.contains(&p.peer_id),
                )
            });

            let allow_local = !st.in_match
                || !st.settings.vanilla_when_peer_unmodded
                || st.local_hero_slug.as_deref() == Some(hero_slug);
            let skin_mod = if allow_local {
                resolve_selected_skin_id(&st, hero_slug)
                    .as_deref()
                    .and_then(|id| st.library.find_mod(hero_slug, id).cloned())
                    .filter(|m| !m.corrupt && m.has_visuals)
            } else {
                None
            };
            let audio_mod = if allow_local {
                resolve_selected_audio_id(&st, hero_slug)
                    .as_deref()
                    .and_then(|id| st.library.find_mod(hero_slug, id).cloned())
                    .filter(|m| !m.corrupt && m.has_audio)
            } else {
                None
            };
            let s_vpk = skin_mod
                .as_ref()
                .and_then(|m| st.library.archives.get(&m.source_vpk_path).cloned());
            let a_vpk = audio_mod
                .as_ref()
                .and_then(|m| st.library.archives.get(&m.source_vpk_path).cloned());
            let l_lbl = ActiveLocalHeroLoadout {
                skin: skin_mod,
                audio: audio_mod,
            }
            .display_name();
            (st.settings.enabled, p_info, s_vpk, a_vpk, l_lbl, mg)
        };

        if !enabled {
            self.bank
                .set_hero_state(hero_slug, HeroActiveState::vanilla())?;
            return Ok(());
        }

        if let Some((Some(cached_path), label, allow_vis, allow_aud)) = peer_info
            && (allow_vis || allow_aud)
            && let Ok(peer_vpk) =
                VpkArchive::open_untrusted_inline(&cached_path, MAX_UNTRUSTED_VPK_BYTES)
        {
            self.apply_hero_vpks(
                hero_slug,
                if allow_vis { Some(&peer_vpk) } else { None },
                if allow_aud { Some(&peer_vpk) } else { None },
                &label,
                model_gen,
                sound_gen,
            )?;
            return Ok(());
        }

        self.apply_hero_vpks(
            hero_slug,
            local_skin_vpk.as_deref(),
            local_audio_vpk.as_deref(),
            &local_label,
            model_gen,
            sound_gen,
        )
    }

    fn visual_roots_for(&self, hero_info: &HeroInfo) -> HeroRootPaths {
        let mut roots = hero_info.roots.clone();
        // Used for single-VPK peer validation where `hero_soundevents_c` lives inline via `sound_plans`.
        if self.sound_plans.contains_key(&hero_info.slug) {
            roots.hero_soundevents_c = None;
        }
        roots
    }

    fn visual_only_roots_for(&self, hero_info: &HeroInfo) -> HeroRootPaths {
        HeroRootPaths {
            slug: hero_info.roots.slug.clone(),
            model_vmdl_c: hero_info.roots.model_vmdl_c.clone(),
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        }
    }

    fn vo_audio_roots_for(&self, hero_info: &HeroInfo) -> HeroRootPaths {
        HeroRootPaths {
            slug: hero_info.roots.slug.clone(),
            model_vmdl_c: None,
            hero_soundevents_c: if self.sound_plans.contains_key(&hero_info.slug) {
                None
            } else {
                hero_info.roots.hero_soundevents_c.clone()
            },
            vo_soundevents_c: hero_info.roots.vo_soundevents_c.clone(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_hero_vpks(
        &self,
        hero_slug: &str,
        skin_vpk: Option<&VpkArchive>,
        audio_vpk: Option<&VpkArchive>,
        label: &str,
        model_gen: u8,
        sound_gen: u8,
    ) -> Result<()> {
        let Some(hero_info) = self.catalog.get(hero_slug) else {
            return Ok(());
        };
        if skin_vpk.is_none() && audio_vpk.is_none() {
            self.bank
                .set_hero_state(hero_slug, HeroActiveState::vanilla())?;
            return Ok(());
        }

        let mut files = BTreeMap::new();
        if let Some(vpk) = skin_vpk {
            let visual_roots = self.visual_only_roots_for(hero_info);
            if let Ok(bundle) = remap_hero_mod(&self.stock, vpk, &visual_roots, model_gen) {
                files.extend(bundle.files);
            }
        }
        if let Some(vpk) = audio_vpk {
            if let Some(plan) = self.sound_plans.get(hero_slug)
                && let Ok((audio_files, _)) = plan.materialize_mod_overrides(sound_gen, vpk)
            {
                files.extend(audio_files);
            }
            let vo_roots = self.vo_audio_roots_for(hero_info);
            if (vo_roots.vo_soundevents_c.is_some() || vo_roots.hero_soundevents_c.is_some())
                && let Ok(vo_bundle) = remap_hero_mod(&self.stock, vpk, &vo_roots, sound_gen)
            {
                files.extend(vo_bundle.files);
            }
        }

        if files.is_empty() {
            self.bank
                .set_hero_state(hero_slug, HeroActiveState::vanilla())?;
        } else if let Err(e) = self.bank.set_hero_state(
            hero_slug,
            HeroActiveState::from_files(format!("{label}@r{sound_gen}"), sound_gen, files),
        ) {
            eprintln!("[synclock-engine] set_hero_state({hero_slug}) failed: {e}");
            return Err(e.into());
        }
        Ok(())
    }

    fn enforce_cache_cap(&self) {
        let cap_bytes = self.state.read().unwrap().settings.cache_cap_mb * 1024 * 1024;
        let blobs_dir = self.cache_dir.join("blobs");
        let Ok(entries) = std::fs::read_dir(&blobs_dir) else {
            return;
        };
        let mut files: Vec<(PathBuf, u64, std::time::SystemTime)> = entries
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let meta = e.metadata().ok()?;
                let mtime = meta.modified().ok()?;
                Some((e.path(), meta.len(), mtime))
            })
            .collect();
        let mut total: u64 = files.iter().map(|(_, len, _)| *len).sum();
        if total <= cap_bytes {
            return;
        }
        // Evict oldest files first (LRU approximation).
        files.sort_by_key(|(_, _, mtime)| *mtime);
        for (path, len, _) in files {
            if total <= cap_bytes {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(len);
            }
        }
    }
}

fn normalize_hero_slug(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    lower.strip_prefix("hero_").unwrap_or(&lower).to_string()
}

fn resolve_selected_skin_id(st: &MutableState, slug: &str) -> Option<String> {
    if let Some(explicit) = st.settings.local_selected_skin.get(slug) {
        return explicit
            .as_deref()
            .filter(|id| {
                st.library
                    .find_mod(slug, id)
                    .is_some_and(|m| !m.corrupt && m.has_visuals)
            })
            .map(str::to_string);
    }
    if let Some(legacy) = st.settings.local_selected_mod.get(slug) {
        return match legacy {
            None => None,
            Some(id) => st
                .library
                .find_mod(slug, id)
                .filter(|m| !m.corrupt && m.has_visuals)
                .map(|m| m.id.clone()),
        };
    }
    let list = st.library.by_hero.get(slug)?;
    list.iter()
        .find(|m| !m.corrupt && m.has_visuals && m.pack_hero_count <= 1)
        .or_else(|| list.iter().find(|m| !m.corrupt && m.has_visuals))
        .map(|m| m.id.clone())
}

fn resolve_selected_audio_id(st: &MutableState, slug: &str) -> Option<String> {
    if let Some(explicit) = st.settings.local_selected_audio.get(slug) {
        return explicit
            .as_deref()
            .filter(|id| {
                st.library
                    .find_mod(slug, id)
                    .is_some_and(|m| !m.corrupt && m.has_audio)
            })
            .map(str::to_string);
    }
    if let Some(legacy) = st.settings.local_selected_mod.get(slug) {
        return match legacy {
            None => None,
            Some(id) => st
                .library
                .find_mod(slug, id)
                .filter(|m| !m.corrupt && m.has_audio)
                .map(|m| m.id.clone()),
        };
    }
    let list = st.library.by_hero.get(slug)?;
    list.iter()
        .find(|m| !m.corrupt && m.has_audio && m.pack_hero_count <= 1)
        .or_else(|| list.iter().find(|m| !m.corrupt && m.has_audio))
        .map(|m| m.id.clone())
}
