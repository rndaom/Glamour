//! Persisted Synclock settings and wire schemas shared with `server/` and `panorama/`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::Result;

static SETTINGS_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub const MIN_DOWNLOAD_WAIT_MS: u64 = 1000;
pub const MAX_DOWNLOAD_WAIT_MS: u64 = 10000;
pub const MIN_CACHE_CAP_MB: u64 = 256;
pub const MAX_CACHE_CAP_MB: u64 = 32768;
pub const DEFAULT_SERVER_URL: &str = "https://synclock.rndaom.com";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SynclockSettings {
    pub enabled: bool,
    pub hide_nsfw: bool,
    pub streamer_sfw_only: bool,
    /// Security default (`false`): auto-sync indexed GameBanana mods and `trusted_peers` only.
    /// When `false`, anonymous raw personal R2 uploads from strangers are blocked until trusted or opted in.
    #[serde(default)]
    pub allow_stranger_uploads: bool,
    pub vanilla_when_peer_unmodded: bool,
    pub max_download_wait_ms: u64,
    pub cache_cap_mb: u64,
    pub server_url: String,
    #[serde(default)]
    pub per_hero_share: BTreeMap<String, bool>,
    #[serde(default)]
    pub per_hero_prefer_local: BTreeMap<String, bool>,
    /// Legacy single-slot solo switcher override (migrated automatically into skin/audio slots).
    #[serde(default)]
    pub local_selected_mod: BTreeMap<String, Option<String>>,
    /// Solo live switcher Skin (3D model/materials/particles) override: heroSlug -> mod id (`None` = vanilla).
    #[serde(default)]
    pub local_selected_skin: BTreeMap<String, Option<String>>,
    /// Solo live switcher Audio/SFX (ability/weapon/VO) override: heroSlug -> mod id (`None` = vanilla).
    #[serde(default)]
    pub local_selected_audio: BTreeMap<String, Option<String>>,
    #[serde(default)]
    pub hidden_peers: BTreeSet<String>,
    #[serde(default)]
    pub muted_peers: BTreeSet<String>,
    /// Friend device IDs whose personal R2 hero slices are trusted even when `allow_stranger_uploads` is false.
    #[serde(default)]
    pub trusted_peers: BTreeSet<String>,
    /// Slice SHA-256 hashes auto-quarantined by the Crash Sentinel after an unclean Deadlock exit.
    #[serde(default)]
    pub quarantined_hashes: BTreeSet<String>,
}

impl Default for SynclockSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            hide_nsfw: true,
            streamer_sfw_only: false,
            allow_stranger_uploads: false,
            vanilla_when_peer_unmodded: false,
            max_download_wait_ms: 3500,
            cache_cap_mb: 2048,
            server_url: "https://synclock.rndaom.com".into(),
            per_hero_share: BTreeMap::new(),
            per_hero_prefer_local: BTreeMap::new(),
            local_selected_mod: BTreeMap::new(),
            local_selected_skin: BTreeMap::new(),
            local_selected_audio: BTreeMap::new(),
            hidden_peers: BTreeSet::new(),
            muted_peers: BTreeSet::new(),
            trusted_peers: BTreeSet::new(),
            quarantined_hashes: BTreeSet::new(),
        }
    }
}

impl SynclockSettings {
    pub fn load_or_default(path: &Path) -> Self {
        let mut settings = match std::fs::read_to_string(path) {
            Ok(raw) => match serde_json::from_str::<Self>(&raw) {
                Ok(parsed) => parsed,
                Err(e) => {
                    let bak = corrupt_backup_path(path);
                    let _ = std::fs::rename(path, &bak);
                    eprintln!(
                        "[synclock-config] warning: corrupt settings at {} ({e}); backed up to {} and reset to defaults",
                        path.display(),
                        bak.display()
                    );
                    Self::default()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => {
                eprintln!(
                    "[synclock-config] warning: failed to read {} ({e}); using defaults",
                    path.display()
                );
                Self::default()
            }
        };
        settings.sanitize_in_place();
        settings
    }

    pub fn sanitize_in_place(&mut self) {
        self.max_download_wait_ms = self
            .max_download_wait_ms
            .clamp(MIN_DOWNLOAD_WAIT_MS, MAX_DOWNLOAD_WAIT_MS);
        self.cache_cap_mb = self.cache_cap_mb.clamp(MIN_CACHE_CAP_MB, MAX_CACHE_CAP_MB);
        if self.server_url.trim().is_empty() {
            self.server_url = DEFAULT_SERVER_URL.into();
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        let seq = SETTINGS_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("settings.json");
        let tmp = path.with_file_name(format!("{file_name}.tmp.{}.{seq}", std::process::id()));
        let write_res = (|| -> std::io::Result<()> {
            let mut f = File::create(&tmp)?;
            f.write_all(json.as_bytes())?;
            f.sync_all()?;
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(())
    }

    pub fn is_hero_shared(&self, slug: &str) -> bool {
        *self.per_hero_share.get(slug).unwrap_or(&true)
    }

    pub fn prefers_local_for(&self, slug: &str) -> bool {
        *self.per_hero_prefer_local.get(slug).unwrap_or(&false)
    }
}

/// Partial update patch sent by Panorama Escape menu.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsPatch {
    pub enabled: Option<bool>,
    pub hide_nsfw: Option<bool>,
    pub streamer_sfw_only: Option<bool>,
    pub allow_stranger_uploads: Option<bool>,
    pub vanilla_when_peer_unmodded: Option<bool>,
    pub max_download_wait_ms: Option<u64>,
    pub cache_cap_mb: Option<u64>,
    pub per_hero_share: Option<BTreeMap<String, bool>>,
    pub per_hero_prefer_local: Option<BTreeMap<String, bool>>,
}

/// Derives an unguessable 64-char hex match room key from `match_id` and private `lobby_id`
/// (both printed together in `console.log`), preventing outsiders who scrape public Deadlock
/// Match IDs from probing or flooding live match rooms.
pub fn room_key_for_match(match_id: &str, lobby_id: &str) -> String {
    crate::identity::sha256_hex(format!("synclock-room:{match_id}:{lobby_id}").as_bytes())
}

/// Sync wire descriptor matching `server/src/protocol.ts`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeroModDescriptor {
    pub hero_slug: String,
    pub slice_sha256: String,
    pub source: String, // "gamebanana" | "r2"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gb_mod_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gb_file_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_url: Option<String>,
    pub display_name: String,
    pub byte_size: u64,
    pub has_visuals: bool,
    pub has_audio: bool,
    pub nsfw: bool,
    pub verified_sfw: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerStateWire {
    pub device_id: String,
    pub roster_heroes: Vec<String>,
    #[serde(default)]
    pub confirmed_hero: Option<String>,
    pub mods: BTreeMap<String, HeroModDescriptor>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiSyncProgress {
    pub active: bool,
    pub completed: usize,
    pub total: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Escape menu UI state snapshot matching `panorama/src/protocol.ts`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeStateSnapshot {
    pub connected: bool,
    pub device_id: String,
    pub sound_gen: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_progress: Option<UiSyncProgress>,
    pub settings: SynclockSettings,
    pub local_heroes: Vec<UiLocalHeroEntry>,
    #[serde(default)]
    pub global_packs: Vec<UiGlobalPackEntry>,
    pub match_state: UiMatchState,
    pub hero_id_map: BTreeMap<u32, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiGlobalPackEntry {
    pub pack_id: String,
    pub name: String,
    pub hero_count: usize,
    #[serde(default)]
    pub visual_hero_count: usize,
    #[serde(default)]
    pub audio_hero_count: usize,
    pub active_hero_count: usize,
    pub active_skin_count: usize,
    pub active_audio_count: usize,
    pub has_visuals: bool,
    pub has_audio: bool,
    pub safety_ok: bool,
    pub unsafe_hero_count: usize,
    pub nsfw: bool,
    pub source_kind: String, // "addons" | "library"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiLocalHeroEntry {
    pub slug: String,
    pub hero_id: u32,
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portrait_image: Option<String>,
    pub installed_mods: Vec<UiInstalledMod>,
    pub active_mod_id: Option<String>,
    pub active_skin_mod_id: Option<String>,
    pub active_audio_mod_id: Option<String>,
    pub share_enabled: bool,
    pub prefer_local: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiInstalledMod {
    pub id: String,
    pub name: String,
    pub slice_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slice_byte_size: Option<u64>,
    pub has_visuals: bool,
    pub has_audio: bool,
    pub safety_ok: bool,
    #[serde(default = "default_true")]
    pub skin_safety_ok: bool,
    #[serde(default = "default_true")]
    pub audio_safety_ok: bool,
    #[serde(default)]
    pub local_only: bool,
    #[serde(default)]
    pub corrupt: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safety_reason: Option<String>,
    pub nsfw: bool,
    pub source_kind: String, // "addons" | "library"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack_id: Option<String>,
    #[serde(default)]
    pub pack_hero_count: usize,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiMatchState {
    pub in_match: bool,
    pub match_id: Option<String>,
    pub local_hero_slug: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_map: Option<String>,
    #[serde(default)]
    pub can_quick_reload_skin: bool,
    #[serde(default)]
    pub pending_skin_reload: bool,
    pub peers: Vec<UiPeerEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiPeerEntry {
    pub peer_id: String,
    pub hero_slug: String,
    pub player_name: String,
    pub mod_name: String,
    pub slice_sha256: String,
    pub status: String, // "Loaded" | "Downloading" | "Vanilla fallback" | "Blocked: NSFW" | "Blocked: Safety" | "Blocked: Unverified Upload" | "Hidden"
    pub hidden: bool,
    pub muted: bool,
    #[serde(default)]
    pub trusted: bool,
    pub nsfw: bool,
    pub missed_window: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum UiCommand {
    RequestState,
    RescanLibrary,
    SelectLocalMod {
        #[serde(rename = "heroSlug")]
        hero_slug: String,
        #[serde(rename = "modId")]
        mod_id: Option<String>,
        /// Optional slot selector: `"skin"` | `"audio"` | `"both"` (defaults to `"both"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slot: Option<String>,
    },
    SelectGlobalPack {
        #[serde(rename = "packId")]
        pack_id: String,
        enabled: bool,
        /// Optional slot selector: `"skin"` | `"audio"` | `"both"` (defaults to `"both"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slot: Option<String>,
        /// When false (default), enabling a broad global pack (`>= 10` heroes) preserves heroes
        /// that already have an active dedicated single-hero mod in that slot.
        #[serde(default, rename = "overrideCustom")]
        override_custom: bool,
    },
    SetPeerOverride {
        #[serde(rename = "peerId")]
        peer_id: String,
        hidden: Option<bool>,
        muted: Option<bool>,
        #[serde(default)]
        trusted: Option<bool>,
    },
    FlagMod {
        #[serde(rename = "sliceSha256")]
        slice_sha256: String,
        reason: String,
    },
    UpdateSettings {
        patch: SettingsPatch,
    },
    ReportRoster {
        #[serde(rename = "localHeroSlug")]
        local_hero_slug: Option<String>,
        players: Vec<RosterPlayerReport>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RosterPlayerReport {
    pub hero_slug: String,
    pub player_name: String,
    pub is_local: bool,
    pub team: String,
}

fn corrupt_backup_path(path: &Path) -> PathBuf {
    let fname = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    path.with_file_name(format!("{fname}.corrupt.bak"))
}

fn non_empty_env_var(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn default_config_dir() -> PathBuf {
    if let Some(explicit) = non_empty_env_var("SYNCLOCK_CONFIG_DIR") {
        return PathBuf::from(explicit);
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = non_empty_env_var("APPDATA") {
            return PathBuf::from(appdata).join("Synclock");
        }
        if let Some(xdg) = non_empty_env_var("XDG_CONFIG_HOME") {
            return PathBuf::from(xdg).join("synclock");
        }
        if let Some(home) = non_empty_env_var("HOME") {
            return PathBuf::from(home).join(".config").join("synclock");
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(xdg) = non_empty_env_var("XDG_CONFIG_HOME") {
            return PathBuf::from(xdg).join("synclock");
        }
        if let Some(home) = non_empty_env_var("HOME") {
            return PathBuf::from(home).join(".config").join("synclock");
        }
        if let Some(appdata) = non_empty_env_var("APPDATA") {
            return PathBuf::from(appdata).join("Synclock");
        }
    }
    PathBuf::from(".synclock")
}

pub fn default_cache_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = non_empty_env_var("LOCALAPPDATA") {
            return PathBuf::from(local).join("Synclock").join("Cache");
        }
        if let Some(xdg) = non_empty_env_var("XDG_CACHE_HOME") {
            return PathBuf::from(xdg).join("synclock");
        }
        if let Some(home) = non_empty_env_var("HOME") {
            return PathBuf::from(home).join(".cache").join("synclock");
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(xdg) = non_empty_env_var("XDG_CACHE_HOME") {
            return PathBuf::from(xdg).join("synclock");
        }
        if let Some(home) = non_empty_env_var("HOME") {
            return PathBuf::from(home).join(".cache").join("synclock");
        }
        if let Some(local) = non_empty_env_var("LOCALAPPDATA") {
            return PathBuf::from(local).join("Synclock").join("Cache");
        }
    }
    PathBuf::from(".synclock-cache")
}
