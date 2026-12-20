//! Persisted Glamour settings and wire schemas shared with `server/` and `panorama/`.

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
pub const DEFAULT_SERVER_URL: &str = "https://glamour.rndaom.com";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GlamourSettings {
    pub enabled: bool,
    pub hide_nsfw: bool,
    pub streamer_sfw_only: bool,
    /// Legacy aggregate flag kept synced to `allow_stranger_custom_skins && allow_stranger_custom_audio`.
    /// Security default (`false`): auto-sync indexed GameBanana mods and `trusted_peers` only.
    #[serde(default)]
    pub allow_stranger_uploads: bool,
    /// Security default (`false`): allow anonymous custom R2 3D skins from untrusted strangers.
    #[serde(default)]
    pub allow_stranger_custom_skins: bool,
    /// Security default (`false`): allow anonymous custom R2 audio/SFX from untrusted strangers.
    #[serde(default)]
    pub allow_stranger_custom_audio: bool,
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
    /// Original-path global sounds: absent inherits legacy hero choices, "vanilla" masks packs.
    pub local_audio_pack: Option<String>,
    #[serde(default)]
    pub hidden_peers: BTreeSet<String>,
    #[serde(default)]
    pub muted_peers: BTreeSet<String>,
    /// Friend device IDs whose personal R2 hero slices are trusted even when stranger toggles are off.
    #[serde(default)]
    pub trusted_peers: BTreeSet<String>,
    /// Optional user-assigned friend nicknames keyed by lowercase 64-char hex device ID.
    #[serde(default)]
    pub trusted_peer_names: BTreeMap<String, String>,
    /// Compatibility list shared with the desktop settings page.
    #[serde(default)]
    pub quarantined_hashes: BTreeSet<String>,
    pub quarantine_version: u8,
    pub quarantine_times: BTreeMap<String, u64>,
    pub crash_strikes: BTreeSet<String>,
    pub last_crash_id: String,
    #[serde(flatten, skip_serializing)]
    pub extra_settings: BTreeMap<String, serde_json::Value>,
}

impl Default for GlamourSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            hide_nsfw: true,
            streamer_sfw_only: false,
            allow_stranger_uploads: false,
            allow_stranger_custom_skins: false,
            allow_stranger_custom_audio: false,
            vanilla_when_peer_unmodded: false,
            max_download_wait_ms: 3500,
            cache_cap_mb: 2048,
            server_url: "https://glamour.rndaom.com".into(),
            per_hero_share: BTreeMap::new(),
            per_hero_prefer_local: BTreeMap::new(),
            local_selected_mod: BTreeMap::new(),
            local_selected_skin: BTreeMap::new(),
            local_selected_audio: BTreeMap::new(),
            local_audio_pack: None,
            hidden_peers: BTreeSet::new(),
            muted_peers: BTreeSet::new(),
            trusted_peers: BTreeSet::new(),
            trusted_peer_names: BTreeMap::new(),
            quarantined_hashes: BTreeSet::new(),
            quarantine_version: 1,
            quarantine_times: BTreeMap::new(),
            crash_strikes: BTreeSet::new(),
            last_crash_id: String::new(),
            extra_settings: BTreeMap::new(),
        }
    }
}

pub fn is_valid_server_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    let Ok(url) = reqwest::Url::parse(trimmed) else {
        return false;
    };
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
        return false;
    };
    match url.scheme() {
        "https" => !host.is_empty(),
        "http" => matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]" | "::1"),
        _ => false,
    }
}

impl GlamourSettings {
    /// Parses settings JSON with backwards-compatible migration from legacy `allowStrangerUploads: true`
    /// into granular `allowStrangerCustomSkins` / `allowStrangerCustomAudio` when those keys were
    /// omitted from the raw JSON object.
    pub fn from_json_str(raw: &str) -> std::result::Result<Self, serde_json::Error> {
        let val: serde_json::Value = serde_json::from_str(raw)?;
        let mut parsed: Self = serde_json::from_value(val.clone())?;
        if val.get("quarantineVersion").is_none() {
            parsed.quarantine_version = 0;
        }
        if let Some(obj) = val.as_object()
            && parsed.allow_stranger_uploads
        {
            if !obj.contains_key("allowStrangerCustomSkins") {
                parsed.allow_stranger_custom_skins = true;
            }
            if !obj.contains_key("allowStrangerCustomAudio") {
                parsed.allow_stranger_custom_audio = true;
            }
        }
        parsed.sanitize_in_place();
        Ok(parsed)
    }

    pub fn load_or_default(path: &Path) -> Self {
        let mut settings = match std::fs::read_to_string(path) {
            Ok(raw) => match Self::from_json_str(&raw) {
                Ok(parsed) => parsed,
                Err(e) => {
                    let bak = corrupt_backup_path(path);
                    let _ = std::fs::rename(path, &bak);
                    eprintln!(
                        "[glamour-config] warning: corrupt settings at {} ({e}); backed up to {} and reset to defaults",
                        path.display(),
                        bak.display()
                    );
                    Self::default()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => {
                eprintln!(
                    "[glamour-config] warning: failed to read {} ({e}); using defaults",
                    path.display()
                );
                Self::default()
            }
        };
        settings.sanitize_in_place();
        settings
    }

    /// Applies stranger-trust patch fields (`allow_stranger_uploads`, `allow_stranger_custom_skins`,
    /// `allow_stranger_custom_audio`) and keeps the legacy aggregate `allow_stranger_uploads` synced
    /// to `allow_stranger_custom_skins && allow_stranger_custom_audio`.
    pub fn apply_stranger_trust_patch(&mut self, patch: &SettingsPatch) {
        if let Some(v) = patch.allow_stranger_uploads {
            if patch.allow_stranger_custom_skins.is_none() {
                self.allow_stranger_custom_skins = v;
            }
            if patch.allow_stranger_custom_audio.is_none() {
                self.allow_stranger_custom_audio = v;
            }
        }
        if let Some(v) = patch.allow_stranger_custom_skins {
            self.allow_stranger_custom_skins = v;
        }
        if let Some(v) = patch.allow_stranger_custom_audio {
            self.allow_stranger_custom_audio = v;
        }
        self.allow_stranger_uploads =
            self.allow_stranger_custom_skins && self.allow_stranger_custom_audio;
    }

    pub fn refresh_quarantine(&mut self, now: u64) -> bool {
        if self.quarantine_version == 0 {
            self.quarantine_version = 1;
            self.quarantined_hashes.clear();
            self.quarantine_times.clear();
            self.crash_strikes.clear();
            return true;
        }
        let mut changed = self.quarantine_times.len() != self.quarantined_hashes.len();
        let before = self.quarantined_hashes.len();
        self.quarantined_hashes.retain(|h| {
            let since = self.quarantine_times.entry(h.clone()).or_insert_with(|| {
                changed = true;
                now
            });
            now.saturating_sub(*since) < 7 * 86400
        });
        self.quarantine_times.retain(|h, _| self.quarantined_hashes.contains(h));
        changed || before != self.quarantined_hashes.len()
    }

    pub fn record_crash(&mut self, id: String, hashes: BTreeSet<String>, now: u64) {
        if id.is_empty() || id == self.last_crash_id {
            return;
        }
        self.last_crash_id = id;
        for h in hashes.intersection(&self.crash_strikes) {
            self.quarantined_hashes.insert(h.clone());
            self.quarantine_times.insert(h.clone(), now);
        }
        self.crash_strikes = hashes.difference(&self.quarantined_hashes).cloned().collect();
    }

    pub fn clear_quarantine(&mut self) {
        self.quarantined_hashes.clear();
        self.quarantine_times.clear();
        self.crash_strikes.clear();
    }

    pub fn sanitize_in_place(&mut self) {
        self.allow_stranger_uploads =
            self.allow_stranger_custom_skins && self.allow_stranger_custom_audio;
        self.max_download_wait_ms = self
            .max_download_wait_ms
            .clamp(MIN_DOWNLOAD_WAIT_MS, MAX_DOWNLOAD_WAIT_MS);
        self.cache_cap_mb = self.cache_cap_mb.clamp(MIN_CACHE_CAP_MB, MAX_CACHE_CAP_MB);
        let trimmed_url = self.server_url.trim().to_string();
        if is_valid_server_url(&trimmed_url) {
            self.server_url = trimmed_url;
        } else {
            self.server_url = DEFAULT_SERVER_URL.into();
        }
        self.quarantined_hashes = self
            .quarantined_hashes
            .iter()
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .collect();
        self.hidden_peers = self
            .hidden_peers
            .iter()
            .map(|p| p.trim().to_ascii_lowercase())
            .filter(|p| !p.is_empty())
            .collect();
        self.muted_peers = self
            .muted_peers
            .iter()
            .map(|p| p.trim().to_ascii_lowercase())
            .filter(|p| !p.is_empty())
            .collect();
        self.trusted_peers = self
            .trusted_peers
            .iter()
            .map(|p| p.trim().to_ascii_lowercase())
            .filter(|p| !p.is_empty())
            .collect();

        let trusted_lower: BTreeSet<String> = self.trusted_peers.clone();
        let mut clean_names = BTreeMap::new();
        for (raw_key, raw_name) in &self.trusted_peer_names {
            let key = raw_key.trim().to_ascii_lowercase();
            let valid_hex_64 = key.len() == 64
                && key
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
            if !valid_hex_64 || !trusted_lower.contains(&key) {
                continue;
            }
            let cleaned: String = raw_name
                .chars()
                .filter(|c| !c.is_control())
                .collect::<String>()
                .trim()
                .chars()
                .take(32)
                .collect();
            if !cleaned.is_empty() {
                clean_names.insert(key, cleaned);
            }
        }
        self.trusted_peer_names = clean_names;
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let mut to_save = self.clone();
        to_save.allow_stranger_uploads =
            to_save.allow_stranger_custom_skins && to_save.allow_stranger_custom_audio;
        // Preserve newer settings on disk without exposing them in snapshots.
        let mut saved = serde_json::to_value(&to_save)?;
        if let Some(fields) = saved.as_object_mut() {
            for (key, value) in to_save.extra_settings {
                fields.entry(key).or_insert(value);
            }
        }
        let json = serde_json::to_string_pretty(&saved)?;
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
        let mut last_err = None;
        for attempt in 0..5u8 {
            match std::fs::rename(&tmp, path) {
                Ok(()) => {
                    last_err = None;
                    break;
                }
                Err(e) => {
                    let retryable = cfg!(windows)
                        || e.kind() == std::io::ErrorKind::PermissionDenied;
                    last_err = Some(e);
                    if !retryable || attempt == 4 {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
            }
        }
        if let Some(e) = last_err {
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
    #[serde(default)]
    pub allow_stranger_custom_skins: Option<bool>,
    #[serde(default)]
    pub allow_stranger_custom_audio: Option<bool>,
    pub vanilla_when_peer_unmodded: Option<bool>,
    pub max_download_wait_ms: Option<u64>,
    pub cache_cap_mb: Option<u64>,
    pub per_hero_share: Option<BTreeMap<String, bool>>,
    pub per_hero_prefer_local: Option<BTreeMap<String, bool>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_url: Option<String>,
}

/// Derives an unguessable 64-char hex match room key from `match_id` and private `lobby_id`
/// (both printed together in `console.log`), preventing outsiders who scrape public Deadlock
/// Match IDs from probing or flooding live match rooms.
pub fn room_key_for_match(match_id: &str, lobby_id: &str) -> String {
    crate::identity::sha256_hex(format!("glamour-room:{match_id}:{lobby_id}").as_bytes())
}

/// Independent decoupled audio layer attached to a GameBanana skin `HeroModDescriptor`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioLayerDescriptor {
    pub slice_sha256: String,
    pub source: String, // "gamebanana" | "r2"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gb_mod_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gb_file_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_url: Option<String>,
    pub display_name: String,
    pub byte_size: u64,
    pub nsfw: bool,
    pub verified_sfw: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_count: Option<u32>,
}

/// Sync wire descriptor matching `server/src/protocol.ts`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeroModDescriptor {
    pub hero_slug: String,
    pub slice_sha256: String,
    pub source: String, // "gamebanana" | "r2"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gb_mod_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gb_file_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_url: Option<String>,
    pub display_name: String,
    pub byte_size: u64,
    pub has_visuals: bool,
    pub has_audio: bool,
    pub nsfw: bool,
    pub verified_sfw: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_layer: Option<AudioLayerDescriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_count: Option<u32>,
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
    #[serde(default)]
    pub audio_restart_pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_progress: Option<UiSyncProgress>,
    pub settings: GlamourSettings,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_audio_active: Option<bool>,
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

fn default_peer_source() -> String {
    "r2".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiPeerEntry {
    pub peer_id: String,
    pub hero_slug: String,
    pub player_name: String,
    pub mod_name: String,
    pub slice_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gb_mod_id: Option<u64>,
    pub status: String, // "Loaded" | "Downloading" | "Vanilla fallback" | "Blocked: NSFW" | "Blocked: Safety" | "Blocked: Unverified Upload" | "Hidden"
    pub hidden: bool,
    pub muted: bool,
    #[serde(default)]
    pub trusted: bool,
    pub nsfw: bool,
    pub missed_window: bool,
    #[serde(default = "default_peer_source")]
    pub source: String,
    #[serde(default = "default_true")]
    pub has_visuals: bool,
    #[serde(default)]
    pub has_audio: bool,
    #[serde(default)]
    pub byte_size: u64,
    #[serde(default)]
    pub report_count: u32,
    #[serde(default)]
    pub audio_pending_approval: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_layer_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_layer_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_layer_bytes: Option<u64>,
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
        #[serde(default, rename = "gbModId")]
        gb_mod_id: Option<u64>,
    },
    UpdateSettings {
        patch: SettingsPatch,
    },
    /// Removes a single quarantined hash (`Some(sha256)`) or clears all quarantined hashes (`None`).
    UnquarantineHash {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hash: Option<String>,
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

/// Reads `primary` env var, falling back to `legacy` (for smooth SyncLock -> Glamour upgrades).
pub fn env_var_with_legacy(primary: &str, legacy: &str) -> Option<String> {
    non_empty_env_var(primary).or_else(|| non_empty_env_var(legacy))
}

pub fn default_config_dir() -> PathBuf {
    if let Some(explicit) = env_var_with_legacy("GLAMOUR_CONFIG_DIR", "SYNCLOCK_CONFIG_DIR") {
        return PathBuf::from(explicit);
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = non_empty_env_var("APPDATA") {
            return PathBuf::from(appdata).join("Glamour");
        }
        if let Some(xdg) = non_empty_env_var("XDG_CONFIG_HOME") {
            return PathBuf::from(xdg).join("glamour");
        }
        if let Some(home) = non_empty_env_var("HOME") {
            return PathBuf::from(home).join(".config").join("glamour");
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(xdg) = non_empty_env_var("XDG_CONFIG_HOME") {
            return PathBuf::from(xdg).join("glamour");
        }
        if let Some(home) = non_empty_env_var("HOME") {
            return PathBuf::from(home).join(".config").join("glamour");
        }
        if let Some(appdata) = non_empty_env_var("APPDATA") {
            return PathBuf::from(appdata).join("Glamour");
        }
    }
    PathBuf::from(".glamour")
}

/// Returns the legacy SyncLock config directory (`~/.config/synclock` or `%APPDATA%\Synclock`)
/// for one-time non-destructive migration to Glamour.
pub fn legacy_synclock_config_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = non_empty_env_var("APPDATA") {
            return Some(PathBuf::from(appdata).join("Synclock"));
        }
        if let Some(xdg) = non_empty_env_var("XDG_CONFIG_HOME") {
            return Some(PathBuf::from(xdg).join("synclock"));
        }
        if let Some(home) = non_empty_env_var("HOME") {
            return Some(PathBuf::from(home).join(".config").join("synclock"));
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(xdg) = non_empty_env_var("XDG_CONFIG_HOME") {
            return Some(PathBuf::from(xdg).join("synclock"));
        }
        if let Some(home) = non_empty_env_var("HOME") {
            return Some(PathBuf::from(home).join(".config").join("synclock"));
        }
        if let Some(appdata) = non_empty_env_var("APPDATA") {
            return Some(PathBuf::from(appdata).join("Synclock"));
        }
    }
    None
}

/// Non-destructively migrates `device.key`, `settings.json` (rewriting the legacy default
/// `https://synclock.rndaom.com` URL to `https://glamour.rndaom.com` while preserving custom
/// self-hosted URLs), and `library/` from `legacy_dir` into `target_dir` when `target_dir`
/// has not yet been initialized.
///
/// Returns `Ok(true)` if any legacy files were migrated, or `Ok(false)` if migration was
/// skipped (e.g., `target_dir` already initialized or `legacy_dir` absent).
pub fn migrate_legacy_synclock_config_from(
    legacy_dir: &Path,
    target_dir: &Path,
) -> std::io::Result<bool> {
    if legacy_dir == target_dir || !legacy_dir.is_dir() {
        return Ok(false);
    }
    if target_dir.join("settings.json").is_file() || target_dir.join("device.key").is_file() {
        return Ok(false);
    }

    let legacy_key = legacy_dir.join("device.key");
    let legacy_settings = legacy_dir.join("settings.json");
    let legacy_library = legacy_dir.join("library");
    if !legacy_key.is_file() && !legacy_settings.is_file() && !legacy_library.is_dir() {
        return Ok(false);
    }

    std::fs::create_dir_all(target_dir)?;
    let mut migrated_any = false;

    if legacy_key.is_file() {
        let dest_key = target_dir.join("device.key");
        if !dest_key.exists() {
            let key_bytes = std::fs::read(&legacy_key)?;
            let seq = SETTINGS_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp_key =
                target_dir.join(format!(".device.key.tmp.{}.{seq}", std::process::id()));
            let write_res = (|| -> std::io::Result<()> {
                let mut opts = std::fs::OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.mode(0o600);
                }
                let mut f = opts.open(&tmp_key)?;
                f.write_all(&key_bytes)?;
                f.sync_all()?;
                Ok(())
            })();
            if let Err(e) = write_res {
                let _ = std::fs::remove_file(&tmp_key);
                return Err(e);
            }
            if let Err(e) = std::fs::rename(&tmp_key, &dest_key) {
                let _ = std::fs::remove_file(&tmp_key);
                return Err(e);
            }
            migrated_any = true;
        }
    }

    if legacy_settings.is_file() {
        let dest_settings = target_dir.join("settings.json");
        if !dest_settings.exists() {
            let raw = std::fs::read_to_string(&legacy_settings)?;
            if let Ok(mut parsed) = GlamourSettings::from_json_str(&raw) {
                let trimmed = parsed.server_url.trim().trim_end_matches('/');
                if trimmed.eq_ignore_ascii_case("https://synclock.rndaom.com") {
                    parsed.server_url = DEFAULT_SERVER_URL.into();
                }
                parsed.sanitize_in_place();
                parsed
                    .save(&dest_settings)
                    .map_err(std::io::Error::other)?;
            } else {
                let seq = SETTINGS_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
                let tmp_settings =
                    target_dir.join(format!("settings.json.tmp.{}.{seq}", std::process::id()));
                let write_res = (|| -> std::io::Result<()> {
                    let mut f = File::create(&tmp_settings)?;
                    f.write_all(raw.as_bytes())?;
                    f.sync_all()?;
                    Ok(())
                })();
                if let Err(e) = write_res {
                    let _ = std::fs::remove_file(&tmp_settings);
                    return Err(e);
                }
                if let Err(e) = std::fs::rename(&tmp_settings, &dest_settings) {
                    let _ = std::fs::remove_file(&tmp_settings);
                    return Err(e);
                }
            }
            migrated_any = true;
        }
    }

    if legacy_library.is_dir() {
        let dest_library = target_dir.join("library");
        std::fs::create_dir_all(&dest_library)?;
        if copy_legacy_library_entries(&legacy_library, &dest_library)? {
            migrated_any = true;
        }
    }

    if migrated_any {
        eprintln!(
            "[glamour-config] migrated legacy Synclock config from {} to {}",
            legacy_dir.display(),
            target_dir.display()
        );
    }
    Ok(migrated_any)
}

fn copy_legacy_library_entries(src_dir: &Path, dst_dir: &Path) -> std::io::Result<bool> {
    let mut copied_any = false;
    for entry in std::fs::read_dir(src_dir)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst_dir.join(entry.file_name());
        if std::fs::symlink_metadata(&dst_path).is_ok() {
            continue;
        }
        let meta = std::fs::symlink_metadata(&src_path)?;
        if meta.file_type().is_symlink() {
            #[cfg(unix)]
            {
                let link_target = std::fs::read_link(&src_path)?;
                std::os::unix::fs::symlink(&link_target, &dst_path)?;
                copied_any = true;
            }
            #[cfg(not(unix))]
            {
                if src_path.is_file() {
                    std::fs::copy(&src_path, &dst_path)?;
                    copied_any = true;
                }
            }
        } else if meta.is_file() {
            std::fs::copy(&src_path, &dst_path)?;
            copied_any = true;
        } else if meta.is_dir() {
            std::fs::create_dir_all(&dst_path)?;
            if copy_legacy_library_entries(&src_path, &dst_path)? {
                copied_any = true;
            }
        }
    }
    Ok(copied_any)
}

/// Runs one-time non-destructive migration from the legacy OS SyncLock config directory into
/// `target_dir` when `target_dir` is uninitialized.
pub fn migrate_legacy_synclock_config_if_needed(target_dir: &Path) -> std::io::Result<bool> {
    let Some(legacy) = legacy_synclock_config_dir() else {
        return Ok(false);
    };
    migrate_legacy_synclock_config_from(&legacy, target_dir)
}

pub fn default_cache_dir() -> PathBuf {
    if let Some(explicit) = env_var_with_legacy("GLAMOUR_CACHE_DIR", "SYNCLOCK_CACHE_DIR") {
        return PathBuf::from(explicit);
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = non_empty_env_var("LOCALAPPDATA") {
            return PathBuf::from(local).join("Glamour").join("Cache");
        }
        if let Some(xdg) = non_empty_env_var("XDG_CACHE_HOME") {
            return PathBuf::from(xdg).join("glamour");
        }
        if let Some(home) = non_empty_env_var("HOME") {
            return PathBuf::from(home).join(".cache").join("glamour");
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(xdg) = non_empty_env_var("XDG_CACHE_HOME") {
            return PathBuf::from(xdg).join("glamour");
        }
        if let Some(home) = non_empty_env_var("HOME") {
            return PathBuf::from(home).join(".cache").join("glamour");
        }
        if let Some(local) = non_empty_env_var("LOCALAPPDATA") {
            return PathBuf::from(local).join("Glamour").join("Cache");
        }
    }
    PathBuf::from(".glamour-cache")
}

#[cfg(test)]
mod migration_tests {
    use super::*;

    fn unique_dir(tag: &str) -> PathBuf {
        let seq = SETTINGS_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "glamour_cfg_mig_{tag}_{}_{seq}",
            std::process::id()
        ))
    }

    #[test]
    fn migration_preserves_unknown_settings_on_disk_only() {
        let dir = unique_dir("unknown");
        let path = dir.join("settings.json");
        let mut settings = GlamourSettings::from_json_str(
            r#"{"future":{"items":[1,true]},"quarantinedHashes":["legacy"]}"#,
        ).unwrap();
        assert!(settings.refresh_quarantine(100));
        settings.save(&path).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        let saved: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(saved["future"]["items"], serde_json::json!([1, true]));
        let mut loaded = GlamourSettings::load_or_default(&path);
        assert!(!loaded.refresh_quarantine(101));
        assert!(serde_json::to_value(loaded).unwrap().get("future").is_none());
        std::fs::write(&path, r#"{"enabled":"#).unwrap();
        assert!(GlamourSettings::load_or_default(&path).enabled);
        assert!(corrupt_backup_path(&path).exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_quarantine_time_requests_save_once() {
        let mut settings = GlamourSettings::default();
        settings.quarantined_hashes.insert("entry".into());
        assert!(settings.refresh_quarantine(100));
        assert!(!settings.refresh_quarantine(200));
        assert!(settings.refresh_quarantine(100 + 7 * 86400));
    }

    #[test]
    fn migrates_legacy_synclock_config_rewriting_default_server_and_preserving_library() {
        let root = unique_dir("default_url");
        let legacy = root.join("synclock");
        let target = root.join("glamour");
        let external_vpk = root.join("external_mod.vpk");
        std::fs::create_dir_all(legacy.join("library")).unwrap();
        std::fs::write(&external_vpk, b"EXTVPK").unwrap();
        std::fs::write(legacy.join("device.key"), b"0123456789abcdef").unwrap();
        std::fs::write(
            legacy.join("settings.json"),
            r#"{"enabled":true,"hideNsfw":false,"serverUrl":"https://synclock.rndaom.com/"}"#,
        )
        .unwrap();
        std::fs::write(legacy.join("library/local_skin.vpk"), b"LOCALVPK").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&external_vpk, legacy.join("library/linked.vpk")).unwrap();

        assert!(migrate_legacy_synclock_config_from(&legacy, &target).unwrap());
        assert_eq!(
            std::fs::read(target.join("device.key")).unwrap(),
            b"0123456789abcdef"
        );
        let migrated = GlamourSettings::load_or_default(&target.join("settings.json"));
        assert_eq!(migrated.server_url, DEFAULT_SERVER_URL);
        assert!(!migrated.hide_nsfw);
        assert_eq!(
            std::fs::read(target.join("library/local_skin.vpk")).unwrap(),
            b"LOCALVPK"
        );
        #[cfg(unix)]
        {
            let link_meta = std::fs::symlink_metadata(target.join("library/linked.vpk")).unwrap();
            assert!(link_meta.file_type().is_symlink());
            assert_eq!(
                std::fs::read_link(target.join("library/linked.vpk")).unwrap(),
                external_vpk
            );
        }
        // Non-destructive: legacy folder stays intact, and a second call is a no-op.
        assert!(legacy.join("device.key").is_file());
        assert!(!migrate_legacy_synclock_config_from(&legacy, &target).unwrap());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn migration_preserves_custom_self_hosted_server_url() {
        let root = unique_dir("custom_url");
        let legacy = root.join("synclock");
        let target = root.join("glamour");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(
            legacy.join("settings.json"),
            r#"{"serverUrl":"https://mods.example.org"}"#,
        )
        .unwrap();

        assert!(migrate_legacy_synclock_config_from(&legacy, &target).unwrap());
        let migrated = GlamourSettings::load_or_default(&target.join("settings.json"));
        assert_eq!(migrated.server_url, "https://mods.example.org");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_allow_stranger_uploads_migrates_and_respects_explicit_granular_flags() {
        let root = unique_dir("stranger_mig");
        std::fs::create_dir_all(&root).unwrap();

        // 1. Legacy JSON with only `allowStrangerUploads: true` migrates BOTH granular flags to true.
        let legacy_path = root.join("legacy_true.json");
        std::fs::write(&legacy_path, r#"{"allowStrangerUploads": true}"#).unwrap();
        let legacy_loaded = GlamourSettings::load_or_default(&legacy_path);
        assert!(legacy_loaded.allow_stranger_custom_skins);
        assert!(legacy_loaded.allow_stranger_custom_audio);
        assert!(legacy_loaded.allow_stranger_uploads);

        // 2. Explicit `false` on skins stays false while missing audio inherits `true`; aggregate syncs to false.
        let split_skins_false = root.join("split_skins_false.json");
        std::fs::write(
            &split_skins_false,
            r#"{"allowStrangerUploads": true, "allowStrangerCustomSkins": false}"#,
        )
        .unwrap();
        let loaded_split = GlamourSettings::load_or_default(&split_skins_false);
        assert!(!loaded_split.allow_stranger_custom_skins);
        assert!(loaded_split.allow_stranger_custom_audio);
        assert!(!loaded_split.allow_stranger_uploads);

        // 3. Explicit `false` on both stays false even if legacy flag was true.
        let both_false = root.join("both_false.json");
        std::fs::write(
            &both_false,
            r#"{"allowStrangerUploads": true, "allowStrangerCustomSkins": false, "allowStrangerCustomAudio": false}"#,
        )
        .unwrap();
        let loaded_false = GlamourSettings::load_or_default(&both_false);
        assert!(!loaded_false.allow_stranger_custom_skins);
        assert!(!loaded_false.allow_stranger_custom_audio);
        assert!(!loaded_false.allow_stranger_uploads);

        // 4. Patching legacy `allow_stranger_uploads` sets both granular flags; patching one granular flag updates aggregate.
        let mut settings = GlamourSettings::default();
        settings.apply_stranger_trust_patch(&SettingsPatch {
            allow_stranger_uploads: Some(true),
            ..Default::default()
        });
        assert!(settings.allow_stranger_custom_skins);
        assert!(settings.allow_stranger_custom_audio);
        assert!(settings.allow_stranger_uploads);

        settings.apply_stranger_trust_patch(&SettingsPatch {
            allow_stranger_custom_skins: Some(false),
            ..Default::default()
        });
        assert!(!settings.allow_stranger_custom_skins);
        assert!(settings.allow_stranger_custom_audio);
        assert!(!settings.allow_stranger_uploads);

        // Save + reload preserves granular split cleanly.
        let roundtrip_path = root.join("roundtrip.json");
        settings.save(&roundtrip_path).unwrap();
        let reloaded = GlamourSettings::load_or_default(&roundtrip_path);
        assert!(!reloaded.allow_stranger_custom_skins);
        assert!(reloaded.allow_stranger_custom_audio);
        assert!(!reloaded.allow_stranger_uploads);

        // 5. `trusted_peer_names` sanitization: lowercase 64-char hex, <= 32 chars, only retained when in `trusted_peers`.
        let valid_peer = "A".repeat(64);
        let valid_peer_lower = "a".repeat(64);
        let untrusted_peer = "b".repeat(64);
        let mut named = GlamourSettings::default();
        named.trusted_peers.insert(valid_peer_lower.clone());
        named
            .trusted_peer_names
            .insert(valid_peer, "  \x07SuperLongFriendNicknameOver32Characters!!  ".into());
        named
            .trusted_peer_names
            .insert(untrusted_peer, "Ghost".into());
        named
            .trusted_peer_names
            .insert("not-hex-64".into(), "BadKey".into());
        named.sanitize_in_place();
        assert_eq!(named.trusted_peer_names.len(), 1);
        assert_eq!(
            named.trusted_peer_names.get(&valid_peer_lower).map(String::as_str),
            Some("SuperLongFriendNicknameOver32Cha")
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ui_peer_entry_and_audio_layer_descriptor_camel_case_json_contract() {
        // Legacy UiPeerEntry JSON without new fields deserializes with locked defaults.
        let legacy_peer_json = r#"{
            "peerId": "peer1",
            "heroSlug": "nano",
            "playerName": "Player 1",
            "modName": "Skin",
            "sliceSha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "status": "Loaded",
            "hidden": false,
            "muted": false,
            "trusted": false,
            "nsfw": false,
            "missedWindow": false
        }"#;
        let parsed: UiPeerEntry = serde_json::from_str(legacy_peer_json).unwrap();
        assert_eq!(parsed.source, "r2");
        assert!(parsed.has_visuals);
        assert!(!parsed.has_audio);
        assert_eq!(parsed.byte_size, 0);
        assert_eq!(parsed.report_count, 0);
        assert!(!parsed.audio_pending_approval);
        assert_eq!(parsed.audio_layer_name, None);
        assert_eq!(parsed.audio_layer_bytes, None);

        // Decoupled HeroModDescriptor with AudioLayerDescriptor serializes exact camelCase keys.
        let desc = HeroModDescriptor {
            hero_slug: "nano".into(),
            slice_sha256: "1".repeat(64),
            source: "gamebanana".into(),
            gb_mod_id: Some(123),
            gb_file_id: Some(456),
            download_url: Some("https://files.gamebanana.com/mods/test.vpk".into()),
            display_name: "GB Calico".into(),
            byte_size: 4096,
            has_visuals: true,
            has_audio: true,
            nsfw: false,
            verified_sfw: true,
            audio_layer: Some(AudioLayerDescriptor {
                slice_sha256: "2".repeat(64),
                source: "r2".into(),
                gb_mod_id: None,
                gb_file_id: None,
                download_url: Some(format!("/v1/slices/{}", "2".repeat(64))),
                display_name: "Custom Meow SFX".into(),
                byte_size: 2048,
                nsfw: false,
                verified_sfw: false,
                report_count: Some(1),
            }),
            report_count: Some(2),
        };
        let v = serde_json::to_value(&desc).unwrap();
        assert_eq!(v["reportCount"], 2);
        assert_eq!(v["audioLayer"]["sliceSha256"], "2".repeat(64));
        assert_eq!(v["audioLayer"]["displayName"], "Custom Meow SFX");
        assert_eq!(v["audioLayer"]["byteSize"], 2048);
        assert_eq!(v["audioLayer"]["verifiedSfw"], false);
        assert_eq!(v["audioLayer"]["reportCount"], 1);
    }

    #[test]
    fn sanitize_normalizes_peer_sets_to_lowercase_and_strips_empty() {
        let mut s = GlamourSettings::default();
        let peer_upper = "AABB".repeat(16);
        let peer_lower = peer_upper.to_ascii_lowercase();
        s.trusted_peers.insert(format!("  {peer_upper}  "));
        s.trusted_peers.insert("   ".into());
        s.hidden_peers.insert("PEER_HIDDEN_UPPER".into());
        s.muted_peers.insert("  Peer_Muted_Mixed ".into());
        s.trusted_peer_names.insert(peer_upper.clone(), "Alice".into());
        s.sanitize_in_place();

        assert!(s.trusted_peers.contains(&peer_lower));
        assert_eq!(s.trusted_peers.len(), 1);
        assert!(s.hidden_peers.contains("peer_hidden_upper"));
        assert!(!s.hidden_peers.contains("PEER_HIDDEN_UPPER"));
        assert!(s.muted_peers.contains("peer_muted_mixed"));
        assert_eq!(
            s.trusted_peer_names.get(&peer_lower).map(String::as_str),
            Some("Alice")
        );
    }
}

#[cfg(test)]
mod quarantine_tests {
    use super::*;

    #[test]
    fn quarantine_migration_strikes_and_expiry() {
        let mut settings = GlamourSettings::from_json_str(r#"{"quarantinedHashes":["old"]}"#).unwrap();
        assert!(settings.refresh_quarantine(100));
        assert!(settings.quarantined_hashes.is_empty());
        let hashes = BTreeSet::from(["abc".to_string()]);
        settings.record_crash("first".into(), hashes.clone(), 101);
        settings.record_crash("first".into(), hashes.clone(), 102);
        assert!(settings.quarantined_hashes.is_empty());
        settings.record_crash("second".into(), hashes.clone(), 103);
        let mut settings = GlamourSettings::from_json_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert!(!settings.refresh_quarantine(102 + 7 * 86400));
        assert_eq!(settings.quarantined_hashes, hashes);
        assert!(settings.refresh_quarantine(103 + 7 * 86400));
        assert!(settings.quarantined_hashes.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn quarantine_launcher_exit_codes() {
        let source = include_str!("../../../launcher/glamour-launch.sh");
        let function = source.split_once("game_exit_clean() {").unwrap().1.split_once("\n}").unwrap().0;
        for code in [0, 1, 5, 9, 29, 130, 132, 134, 135, 136, 137, 139, 143, 253] {
            let result = std::process::Command::new("bash")
                .args(["-c", function, "test", &code.to_string()]).output().unwrap();
            assert!(result.status.success());
            assert_eq!(result.stdout, matches!(code, 0 | 130 | 137 | 143).to_string().as_bytes());
        }
    }
}
