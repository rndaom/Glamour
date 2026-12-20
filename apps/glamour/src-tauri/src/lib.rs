//! Tauri v2 desktop host for Glamour.
//!
//! Exposes the strongly-typed IPC bridge consumed by `apps/glamour/src/lib/ipc.ts`
//! and delegates all domain logic directly to `glamour-desktop-core`.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use glamour_desktop_core::branding;
use glamour_desktop_core::health::{
    self, HealthCheckOptions, HealthCheckReport, RemediationOptions,
};
use glamour_desktop_core::installer_sync::{
    self, SetupRequest as CoreSetupRequest, SetupStatus as CoreSetupStatus,
    UninstallRequest as CoreUninstallRequest, UninstallStatus as CoreUninstallStatus,
};
use glamour_desktop_core::mod_overview::{self, WardrobeOverview, WardrobeStats};
use glamour_desktop_core::runtime_status;
use glamour_desktop_core::steam_vdf::{self, SteamDiscovery};
use glamour_desktop_core::updater::{self, UpdateCheckResult};
use serde::{Deserialize, Serialize};
use glamour_agent::config::{
    BridgeStateSnapshot, GlamourSettings, SettingsPatch, UiCommand, UiPeerEntry, UiSyncProgress,
    default_cache_dir, default_config_dir, is_valid_server_url,
    migrate_legacy_synclock_config_if_needed,
};
use glamour_agent::identity::DeviceIdentity;
use tauri::image::Image as TauriImage;
use tauri::menu::{MenuBuilder, MenuItemBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager};
use tauri_plugin_opener::OpenerExt;

const TRAY_ICON_PNG: &[u8] = include_bytes!("../icons/32x32.png");
const TRAY_ID: &str = "glamour-tray";
const MENU_SHOW_ID: &str = "tray_show";
const MENU_QUIT_ID: &str = "tray_quit";

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const MAX_PORTRAIT_BYTES: u64 = 8 * 1024 * 1024;
const MAX_LOCAL_FONT_BYTES: u64 = 4 * 1024 * 1024;

static GLAMOUR_SET_DMABUF_DISABLE: AtomicBool = AtomicBool::new(false);
static PORTRAIT_EXTRACT_LOCK: Mutex<()> = Mutex::new(());
static RUNTIME_SYNC_LOCK: Mutex<()> = Mutex::new(());

/// Records that Glamour itself injected `WEBKIT_DISABLE_DMABUF_RENDERER=1` at startup so spawned
/// child tools (e.g. `xdg-open` launching a browser) do not inherit our WebKitGTK workaround.
pub fn mark_dmabuf_disabled_by_glamour() {
    GLAMOUR_SET_DMABUF_DISABLE.store(true, Ordering::Relaxed);
}

#[cfg(target_os = "linux")]
fn scrub_glamour_child_env(cmd: &mut Command) {
    steam_vdf::sanitize_linux_appimage_env(cmd);
    if GLAMOUR_SET_DMABUF_DISABLE.load(Ordering::Relaxed) {
        cmd.env_remove("WEBKIT_DISABLE_DMABUF_RENDERER");
    }
}

/// Synchronizes an already-installed runtime prefix with bundled `glamour-agent`, launcher
/// scripts, and Panorama UI assets, serialized against concurrent startup/launch syncs.
fn sync_runtime_prefix_serialized(resource_dir: Option<&Path>) {
    let _guard = RUNTIME_SYNC_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let prefix = branding::canonical_runtime_prefix();
    let _ = installer_sync::record_desktop_binary_path(&prefix);
    let _ = installer_sync::sync_installed_runtime_if_needed(resource_dir, Some(&prefix), None);
}

/// Runs headless post-install runtime sync (used by the Windows NSIS `POSTINSTALL` hook via
/// `Glamour.exe --sync-runtime`) so upgrades immediately refresh `%LOCALAPPDATA%\Glamour` even if
/// the user launches Deadlock directly from Steam without opening the desktop app.
pub fn run_headless_sync_runtime() {
    let resource_dir = std::env::current_exe().ok().and_then(|exe| {
        let dir = branding::strip_windows_verbatim_prefix(exe.parent()?);
        let runtime = dir.join("runtime");
        if runtime.is_dir() {
            Some(runtime)
        } else {
            Some(dir)
        }
    });
    sync_runtime_prefix_serialized(resource_dir.as_deref());
}

/// Runs headless uninstall cleanup (used by the Windows NSIS `PREUNINSTALL` hook via
/// `Glamour.exe --uninstall-cleanup`). Strips Steam launch options (when Steam is closed),
/// restores `gameinfo.gi`, and unmounts/removes any virtual mountpoint while preserving the
/// user's local mod library and settings.
pub fn run_headless_uninstall_cleanup() {
    let _guard = RUNTIME_SYNC_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let prefix = branding::canonical_runtime_prefix();
    let config_dir = default_config_dir();
    let cache_dir = default_cache_dir();
    let res = installer_sync::uninstall_one_click(CoreUninstallRequest {
        steam_root: None,
        prefix: Some(prefix.clone()),
        citadel_dir: None,
        config_dir: Some(config_dir),
        cache_dir: Some(cache_dir),
        account_ids: Vec::new(),
        auto_restart_steam: false,
        relaunch_steam_after_patch: false,
        remove_runtime_prefix: true,
        purge_user_data: false,
    });
    // Even if Steam is running (preventing localconfig.vdf edits without closing Steam),
    // still clean `gameinfo.gi`, virtual mountpoints, and runtime-owned artifacts in `$INSTDIR`.
    if let Ok(outcome) = res
        && outcome.status == CoreUninstallStatus::SteamRunning
    {
        let _ = installer_sync::cleanup_non_steam_uninstall_artifacts(&prefix, None, true);
    }
}

fn is_valid_external_https_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.strip_prefix("https://") else {
        return false;
    };
    if rest.is_empty()
        || trimmed.len() > 2048
        || trimmed
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = after_open.split_once(']') else {
            return false;
        };
        if !tail.is_empty() && !tail.starts_with(':') {
            return false;
        }
        ipv6
    } else {
        authority.split(':').next().unwrap_or("")
    };
    !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':'))
}

const LOCAL_DEADLOCK_FONTS: &[(&str, &str, &str, &str, &str)] = &[
    (
        "valveoracle-medium.ttf",
        "DeadlockOracle",
        "500",
        "normal",
        "font/ttf",
    ),
    (
        "valveoracle-semibold.ttf",
        "DeadlockOracle",
        "600",
        "normal",
        "font/ttf",
    ),
    (
        "valvepulp-bold.ttf",
        "DeadlockPulp",
        "700",
        "normal",
        "font/ttf",
    ),
    (
        "radiance-regular.otf",
        "DeadlockRadiance",
        "400",
        "normal",
        "font/otf",
    ),
    (
        "radiance-semibold.otf",
        "DeadlockRadiance",
        "600",
        "normal",
        "font/otf",
    ),
];

// ---------------------------------------------------------------------------
// IPC DTOs (camelCase — schema-locked with apps/glamour/src/lib/ipc.ts)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub name: String,
    pub version: String,
    pub platform: String,
    pub arch: String,
    pub repo_url: String,
    pub signpath_policy_url: String,
    pub config_dir: String,
    pub cache_dir: String,
    pub runtime_prefix: String,
    pub runtime_state_dir: String,
    pub agent_log_path: String,
    pub citadel_dir: Option<String>,
    pub device_id: Option<String>,
    pub software_renderer: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveRuntimeStatus {
    pub state: String,
    pub agent_running: bool,
    pub agent_pid: Option<u32>,
    pub agent_version: Option<String>,
    pub mount_mode: Option<String>,
    #[serde(default)]
    pub audio_restart_pending: bool,
    pub bridge_port: Option<u16>,
    pub steam_configured: bool,
    pub deadlock_found: bool,
    pub server_url: String,
    pub active_match_id: Option<String>,
    pub current_map: Option<String>,
    pub local_hero_slug: Option<String>,
    pub active_peers: Vec<UiPeerEntry>,
    pub sync_progress: Option<UiSyncProgress>,
    pub updated_at_epoch_s: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupSteamRequest {
    #[serde(default)]
    pub account_ids: Vec<String>,
    #[serde(default)]
    pub auto_restart_steam: bool,
    pub citadel_dir: Option<String>,
    pub config_dir: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupResult {
    pub status: String,
    pub message: String,
    pub configured_accounts: Vec<String>,
    pub backup_paths: Vec<String>,
    pub manual_launch_options: String,
    pub steam_restarted: bool,
    pub files_copied: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UninstallRequest {
    #[serde(default)]
    pub account_ids: Vec<String>,
    #[serde(default)]
    pub auto_restart_steam: bool,
    #[serde(default = "default_true")]
    pub remove_runtime_files: bool,
    #[serde(default)]
    pub purge_user_data: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UninstallResult {
    pub status: String,
    pub message: String,
    pub restored_accounts: Vec<String>,
    pub removed_paths: Vec<String>,
    pub gameinfo_cleaned: bool,
    pub prefix_removed: bool,
    pub user_data_purged: bool,
    pub steam_restarted: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlamourSettingsPatch {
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
    pub server_url: Option<String>,
    pub per_hero_share: Option<BTreeMap<String, bool>>,
    pub per_hero_prefer_local: Option<BTreeMap<String, bool>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportVpkResponse {
    pub imported_path: String,
    pub file_name: String,
    pub byte_size: u64,
    pub renamed: bool,
    pub overview: WardrobeOverview,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClearPeerCacheResponse {
    pub removed_files: usize,
    pub freed_bytes: u64,
    pub stats: WardrobeStats,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthRemediationResponse {
    pub action_id: String,
    pub ok: bool,
    pub needs_steam_restart: bool,
    pub message: String,
    pub report: HealthCheckReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalDeadlockFont {
    pub family: String,
    pub weight: String,
    pub style: String,
    pub mime: String,
    pub data_base64: String,
}

// ---------------------------------------------------------------------------
// Internal Helpers
// ---------------------------------------------------------------------------

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn bundled_runtime_dir(app: &tauri::AppHandle) -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        for anc in manifest_dir.ancestors().skip(1).take(5) {
            if anc.join("panorama/dist/files").is_dir()
                && anc.join("launcher").is_dir()
                && (anc
                    .join("target/release")
                    .join(branding::agent_binary_filename())
                    .is_file()
                    || anc
                        .join("target/debug")
                        .join(branding::agent_binary_filename())
                        .is_file())
            {
                return Some(anc.to_path_buf());
            }
        }
    }

    if let Ok(raw_res) = app.path().resource_dir() {
        let res_dir = branding::strip_windows_verbatim_prefix(&raw_res);
        let runtime = res_dir.join("runtime");
        if runtime.is_dir() {
            return Some(runtime);
        }
        if res_dir.is_dir() {
            return Some(res_dir);
        }
    }

    // Portable Linux tarballs store bundled assets at `<pkg>/resources/runtime` relative to `<pkg>/bin/glamour`.
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent().and_then(Path::parent)
    {
        let portable_runtime = parent.join("resources").join("runtime");
        if portable_runtime.is_dir() {
            return Some(portable_runtime);
        }
    }
    None
}

fn resolve_citadel_dir() -> Option<PathBuf> {
    let steam_root = steam_vdf::discover_steam_root();
    steam_vdf::resolve_existing_citadel_dir(None, steam_root.as_deref())
}

fn load_wardrobe_sync() -> Result<WardrobeOverview, String> {
    let citadel_dir = resolve_citadel_dir();
    let config_dir = default_config_dir();
    mod_overview::get_wardrobe_overview(citadel_dir.as_deref(), &config_dir)
        .map_err(|e| format!("failed to load wardrobe overview: {e}"))
}

fn is_valid_hero_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 64
        && slug
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn read_png_as_data_url(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() < PNG_SIGNATURE.len() as u64 || meta.len() > MAX_PORTRAIT_BYTES
    {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if !bytes.starts_with(PNG_SIGNATURE) {
        return None;
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Some(format!("data:image/png;base64,{encoded}"))
}

// ---------------------------------------------------------------------------
// Tauri IPC Commands (23 Commands)
// ---------------------------------------------------------------------------

#[cfg(any(target_os = "linux", test))]
fn env_flag_enabled_value(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| {
        let trimmed = v.trim();
        !trimmed.is_empty() && trimmed != "0" && !trimmed.eq_ignore_ascii_case("false")
    })
}

/// Returns `true` when the desktop WebView is running without GPU compositing
/// (e.g. Linux WebKitGTK with `WEBKIT_DISABLE_DMABUF_RENDERER=1`), so the UI
/// can disable continuous full-screen radial animations and `backdrop-filter`
/// blur that otherwise saturate WebKitWebProcess's main thread on CPU.
pub fn is_software_renderer() -> bool {
    #[cfg(target_os = "linux")]
    {
        const SOFTWARE_ENV_VARS: &[&str] = &[
            "WEBKIT_DISABLE_DMABUF_RENDERER",
            "WEBKIT_DISABLE_COMPOSITING_MODE",
            "WEBKIT_SKIA_ENABLE_CPU_RENDERING",
        ];
        SOFTWARE_ENV_VARS
            .iter()
            .any(|key| env_flag_enabled_value(std::env::var(key).ok().as_deref()))
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

#[tauri::command]
async fn get_app_info() -> Result<AppInfo, String> {
    tokio::task::spawn_blocking(|| {
        let info = branding::branding_info();
        let citadel_dir = resolve_citadel_dir().map(|p| p.to_string_lossy().into_owned());
        let config_dir = default_config_dir();
        let _ = migrate_legacy_synclock_config_if_needed(&config_dir);
        let device_id = DeviceIdentity::load_or_create(&config_dir.join("device.key"))
            .ok()
            .map(|id| id.device_id);
        AppInfo {
            name: info.app_name,
            version: info.app_version,
            platform: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            repo_url: format!(
                "https://github.com/{}/{}",
                info.github_owner, info.github_repo
            ),
            signpath_policy_url: info.signpath_policy_url,
            config_dir: info.config_dir,
            cache_dir: info.cache_dir,
            runtime_prefix: info.runtime_prefix,
            runtime_state_dir: info.runtime_state_dir,
            agent_log_path: info.agent_log_path,
            citadel_dir,
            device_id,
            software_renderer: is_software_renderer(),
        }
    })
    .await
    .map_err(|e| format!("get_app_info task failed: {e}"))
}

fn audio_restart_pending(snapshot: Option<&serde_json::Value>) -> bool {
    snapshot
        .and_then(|v| v.get("audioRestartPending").or_else(|| v.get("audio_restart_pending")))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

#[tauri::command]
async fn get_live_status() -> Result<LiveRuntimeStatus, String> {
    let (steam_configured, deadlock_found, default_server_url) =
        tokio::task::spawn_blocking(|| {
            let steam = steam_vdf::discover_steam(None, None);
            let configured = steam.launch_options_ready();
            let found = steam.deadlock_citadel_dir.is_some();
            let settings = GlamourSettings::load_or_default(&default_config_dir().join("settings.json"));
            (configured, found, settings.server_url)
        })
        .await
        .map_err(|e| format!("get_live_status discovery task failed: {e}"))?;

    let beacon_path = branding::runtime_beacon_path();
    let core = runtime_status::get_live_runtime_status_with_beacon(
        &beacon_path,
        steam_configured,
        deadlock_found,
        default_server_url,
    )
    .await;
    let parsed_snap = core
        .live_snapshot
        .as_ref()
        .and_then(|v| serde_json::from_value::<BridgeStateSnapshot>(v.clone()).ok());

    let (active_match_id, current_map, local_hero_slug, active_peers, sync_progress) =
        if let Some(snap) = parsed_snap {
            (
                snap.match_state.match_id,
                snap.match_state.current_map,
                snap.match_state.local_hero_slug,
                snap.match_state.peers,
                snap.sync_progress,
            )
        } else {
            (None, None, None, Vec::new(), None)
        };

    Ok(LiveRuntimeStatus {
        state: core.state,
        agent_running: core.agent_running,
        agent_pid: core.agent_pid,
        agent_version: core.agent_version,
        mount_mode: core.mount_mode,
        audio_restart_pending: audio_restart_pending(core.live_snapshot.as_ref()),
        bridge_port: core.bridge_port,
        steam_configured: core.steam_configured,
        deadlock_found: core.deadlock_found,
        server_url: core.server_url,
        active_match_id,
        current_map,
        local_hero_slug,
        active_peers,
        sync_progress,
        updated_at_epoch_s: unix_now_secs(),
    })
}

#[tauri::command]
async fn get_steam_discovery() -> Result<SteamDiscovery, String> {
    tokio::task::spawn_blocking(|| steam_vdf::discover_steam(None, None))
        .await
        .map_err(|e| format!("get_steam_discovery task failed: {e}"))
}

#[tauri::command]
async fn setup_steam_one_click(
    app: tauri::AppHandle,
    req: SetupSteamRequest,
) -> Result<SetupResult, String> {
    let resource_dir = bundled_runtime_dir(&app);
    tokio::task::spawn_blocking(move || {
        let _guard = RUNTIME_SYNC_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let core_req = CoreSetupRequest {
            resource_dir,
            steam_root: None,
            prefix: None,
            citadel_dir: req
                .citadel_dir
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
            config_dir: req
                .config_dir
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
            server_url: None,
            bridge_url: None,
            account_ids: req.account_ids,
            auto_restart_steam: req.auto_restart_steam,
            relaunch_steam_after_patch: true,
        };

        match installer_sync::setup_steam_one_click(core_req) {
            Ok(res) => {
                let status = match res.status {
                    CoreSetupStatus::Configured => "installed",
                    CoreSetupStatus::SteamRunning => "steam_running",
                    CoreSetupStatus::NoSteamAccounts => "steam_not_found",
                };
                let configured_accounts = res
                    .patched_accounts
                    .iter()
                    .map(|p| p.account_id.clone())
                    .collect();
                let backup_paths = res
                    .patched_accounts
                    .iter()
                    .filter_map(|p| {
                        p.backup_path
                            .as_ref()
                            .map(|b| b.to_string_lossy().into_owned())
                    })
                    .collect();
                SetupResult {
                    status: status.to_string(),
                    message: res.message,
                    configured_accounts,
                    backup_paths,
                    manual_launch_options: res.manual_launch_options,
                    steam_restarted: res.steam_restarted,
                    files_copied: res.sync.files_copied,
                }
            }
            Err(err) => {
                let fallback_opts = steam_vdf::discover_steam(None, None).recommended_launch_options;
                SetupResult {
                    status: "error".to_string(),
                    message: err.to_string(),
                    configured_accounts: Vec::new(),
                    backup_paths: Vec::new(),
                    manual_launch_options: fallback_opts,
                    steam_restarted: false,
                    files_copied: 0,
                }
            }
        }
    })
    .await
    .map_err(|e| format!("setup_steam_one_click task failed: {e}"))
}

#[tauri::command]
async fn uninstall_one_click(req: UninstallRequest) -> Result<UninstallResult, String> {
    tokio::task::spawn_blocking(move || {
        let _guard = RUNTIME_SYNC_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prefix = branding::canonical_runtime_prefix();
        let config_dir = default_config_dir();
        let cache_dir = default_cache_dir();

        let core_req = CoreUninstallRequest {
            steam_root: None,
            prefix: Some(prefix.clone()),
            citadel_dir: None,
            config_dir: Some(config_dir.clone()),
            cache_dir: Some(cache_dir.clone()),
            account_ids: req.account_ids,
            auto_restart_steam: req.auto_restart_steam,
            relaunch_steam_after_patch: true,
            remove_runtime_prefix: req.remove_runtime_files,
            purge_user_data: req.purge_user_data,
        };

        match installer_sync::uninstall_one_click(core_req) {
            Ok(res) => {
                let status = match res.status {
                    CoreUninstallStatus::Uninstalled => "uninstalled",
                    CoreUninstallStatus::SteamRunning => "steam_running",
                };
                let restored_accounts = res
                    .patched_accounts
                    .iter()
                    .filter(|p| p.changed)
                    .map(|p| p.account_id.clone())
                    .collect();
                let removed_paths: Vec<String> = res
                    .removed_paths
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                UninstallResult {
                    status: status.to_string(),
                    message: res.message,
                    restored_accounts,
                    removed_paths,
                    gameinfo_cleaned: res.gameinfo_cleaned,
                    prefix_removed: res.prefix_removed,
                    user_data_purged: res.user_data_purged,
                    steam_restarted: res.steam_restarted,
                }
            }
            Err(err) => UninstallResult {
                status: "error".to_string(),
                message: err.to_string(),
                restored_accounts: Vec::new(),
                removed_paths: Vec::new(),
                gameinfo_cleaned: false,
                prefix_removed: false,
                user_data_purged: false,
                steam_restarted: false,
            },
        }
    })
    .await
    .map_err(|e| format!("uninstall_one_click task failed: {e}"))
}

#[tauri::command]
async fn launch_deadlock(app: tauri::AppHandle) -> Result<(), String> {
    let resource_dir = bundled_runtime_dir(&app);
    tokio::task::spawn_blocking(move || {
        // Ensure any upgraded agent binary, launcher script, or Panorama UI bundle is synced
        // synchronously BEFORE Steam starts Deadlock so a stale agent can never launch.
        sync_runtime_prefix_serialized(resource_dir.as_deref());
        steam_vdf::launch_deadlock().map_err(|e| format!("failed to launch Deadlock: {e}"))
    })
    .await
    .map_err(|e| format!("launch_deadlock task failed: {e}"))?
}

#[tauri::command]
async fn get_wardrobe_overview(force_rescan: Option<bool>) -> Result<WardrobeOverview, String> {
    if force_rescan.unwrap_or(false)
        && let Ok(cmd) = serde_json::to_value(UiCommand::RescanLibrary)
    {
        let _ = runtime_status::forward_live_command(&cmd).await;
    }
    tokio::task::spawn_blocking(load_wardrobe_sync)
        .await
        .map_err(|e| format!("get_wardrobe_overview task failed: {e}"))?
}

#[tauri::command]
async fn get_hero_portrait_data_url(hero_slug: String) -> Result<Option<String>, String> {
    let slug = hero_slug.trim().to_ascii_lowercase();
    if !is_valid_hero_slug(&slug) {
        return Err("invalid hero slug".to_string());
    }

    tokio::task::spawn_blocking(move || {
        let cache_dir = default_cache_dir();
        let cached_png = cache_dir.join("portraits").join(format!("{slug}.png"));
        if let Some(url) = read_png_as_data_url(&cached_png) {
            return Ok(Some(url));
        }

        // Serialize cold-cache extraction so 46 concurrent portrait cards don't open pak01_dir.vpk
        // simultaneously on first render.
        let _guard = PORTRAIT_EXTRACT_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(url) = read_png_as_data_url(&cached_png) {
            return Ok(Some(url));
        }

        if let Some(citadel_dir) = resolve_citadel_dir() {
            let extracted = mod_overview::extract_hero_portraits(&citadel_dir, &cache_dir);
            if let Some(path) = extracted.get(&slug)
                && let Some(url) = read_png_as_data_url(path)
            {
                return Ok(Some(url));
            }
        }

        Ok(None)
    })
    .await
    .map_err(|e| format!("get_hero_portrait_data_url task failed: {e}"))?
}

#[tauri::command]
async fn select_hero_slot(
    hero_slug: String,
    slot: String,
    mod_id: Option<String>,
) -> Result<WardrobeOverview, String> {
    let config_dir = default_config_dir();
    mod_overview::select_hero_slot(&config_dir, &hero_slug, &slot, mod_id)
        .await
        .map_err(|e| format!("failed to select hero slot: {e}"))?;
    tokio::task::spawn_blocking(load_wardrobe_sync)
        .await
        .map_err(|e| format!("select_hero_slot reload failed: {e}"))?
}

#[tauri::command]
async fn select_global_pack(
    pack_id: String,
    enabled: bool,
    slot: Option<String>,
    override_custom: Option<bool>,
) -> Result<WardrobeOverview, String> {
    let config_dir = default_config_dir();
    let citadel_dir = tokio::task::spawn_blocking(resolve_citadel_dir)
        .await
        .map_err(|e| format!("resolve_citadel_dir failed: {e}"))?;
    mod_overview::select_global_pack(
        &config_dir,
        citadel_dir.as_deref(),
        &pack_id,
        enabled,
        slot.as_deref(),
        override_custom.unwrap_or(false),
    )
    .await
    .map_err(|e| format!("failed to toggle global pack: {e}"))?;
    tokio::task::spawn_blocking(load_wardrobe_sync)
        .await
        .map_err(|e| format!("select_global_pack reload failed: {e}"))?
}

#[tauri::command]
async fn set_hero_sharing(
    hero_slug: String,
    share_mine: Option<bool>,
    see_others: Option<bool>,
) -> Result<WardrobeOverview, String> {
    let config_dir = default_config_dir();
    mod_overview::set_hero_sharing(&config_dir, &hero_slug, share_mine, see_others)
        .await
        .map_err(|e| format!("failed to update hero sharing: {e}"))?;
    tokio::task::spawn_blocking(load_wardrobe_sync)
        .await
        .map_err(|e| format!("set_hero_sharing reload failed: {e}"))?
}

#[tauri::command]
async fn set_peer_override(
    peer_id: String,
    hidden: Option<bool>,
    muted: Option<bool>,
    trusted: Option<bool>,
) -> Result<GlamourSettings, String> {
    let config_dir = default_config_dir();
    mod_overview::set_peer_override(&config_dir, &peer_id, hidden, muted, trusted)
        .await
        .map(|res| res.settings)
        .map_err(|e| format!("failed to update peer override: {e}"))
}

#[tauri::command]
async fn update_settings(patch: GlamourSettingsPatch) -> Result<GlamourSettings, String> {
    let config_dir = default_config_dir();
    let validated_server_url = if let Some(raw_url) = patch.server_url {
        let trimmed = raw_url.trim().trim_end_matches('/').to_string();
        if !is_valid_server_url(&trimmed) {
            return Err(
                "invalid server URL (expected https://... or http://127.0.0.1 / localhost)"
                    .to_string(),
            );
        }
        Some(trimmed)
    } else {
        None
    };

    let core_patch = SettingsPatch {
        enabled: patch.enabled,
        hide_nsfw: patch.hide_nsfw,
        streamer_sfw_only: patch.streamer_sfw_only,
        allow_stranger_uploads: patch.allow_stranger_uploads,
        allow_stranger_custom_skins: patch.allow_stranger_custom_skins,
        allow_stranger_custom_audio: patch.allow_stranger_custom_audio,
        vanilla_when_peer_unmodded: patch.vanilla_when_peer_unmodded,
        max_download_wait_ms: patch.max_download_wait_ms,
        cache_cap_mb: patch.cache_cap_mb,
        per_hero_share: patch.per_hero_share,
        per_hero_prefer_local: patch.per_hero_prefer_local,
        server_url: validated_server_url.clone(),
    };

    let patch_for_disk = core_patch.clone();
    let updated = tokio::task::spawn_blocking(move || -> Result<GlamourSettings, String> {
        let settings_path = config_dir.join("settings.json");
        let mut settings = GlamourSettings::load_or_default(&settings_path);
        if let Some(v) = patch_for_disk.enabled {
            settings.enabled = v;
        }
        if let Some(v) = patch_for_disk.hide_nsfw {
            settings.hide_nsfw = v;
        }
        if let Some(v) = patch_for_disk.streamer_sfw_only {
            settings.streamer_sfw_only = v;
        }
        settings.apply_stranger_trust_patch(&patch_for_disk);
        if let Some(v) = patch_for_disk.vanilla_when_peer_unmodded {
            settings.vanilla_when_peer_unmodded = v;
        }
        if let Some(v) = patch_for_disk.max_download_wait_ms {
            settings.max_download_wait_ms = v;
        }
        if let Some(v) = patch_for_disk.cache_cap_mb {
            settings.cache_cap_mb = v;
        }
        if let Some(ref map) = patch_for_disk.per_hero_share {
            for (k, &v) in map {
                settings.per_hero_share.insert(k.to_ascii_lowercase(), v);
            }
        }
        if let Some(ref map) = patch_for_disk.per_hero_prefer_local {
            for (k, &v) in map {
                settings
                    .per_hero_prefer_local
                    .insert(k.to_ascii_lowercase(), v);
            }
        }
        if let Some(url) = validated_server_url {
            settings.server_url = url;
        }
        settings.sanitize_in_place();
        settings
            .save(&settings_path)
            .map_err(|e| format!("failed to persist settings: {e}"))?;
        Ok(settings)
    })
    .await
    .map_err(|e| format!("update_settings task failed: {e}"))??;

    if let Ok(cmd) = serde_json::to_value(UiCommand::UpdateSettings { patch: core_patch }) {
        let _ = runtime_status::forward_live_command(&cmd).await;
    }

    Ok(updated)
}

#[tauri::command]
async fn import_vpk_file(source_path: String) -> Result<ImportVpkResponse, String> {
    let imported = tokio::task::spawn_blocking(move || {
        let config_dir = default_config_dir();
        mod_overview::import_vpk_to_library(&config_dir, Path::new(&source_path))
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("import_vpk_file task failed: {e}"))??;

    if let Ok(cmd) = serde_json::to_value(UiCommand::RescanLibrary) {
        let _ = runtime_status::forward_live_command(&cmd).await;
    }

    let overview = tokio::task::spawn_blocking(load_wardrobe_sync)
        .await
        .map_err(|e| format!("import_vpk_file reload failed: {e}"))??;

    Ok(ImportVpkResponse {
        imported_path: imported.destination_path.to_string_lossy().into_owned(),
        file_name: imported.file_name,
        byte_size: imported.byte_size,
        renamed: imported.renamed,
        overview,
    })
}

#[tauri::command]
async fn clear_peer_cache() -> Result<ClearPeerCacheResponse, String> {
    tokio::task::spawn_blocking(|| {
        let cleared = mod_overview::clear_peer_cache(None)
            .map_err(|e| format!("failed to clear peer cache: {e}"))?;
        let overview = load_wardrobe_sync()?;
        Ok(ClearPeerCacheResponse {
            removed_files: cleared.removed_files,
            freed_bytes: cleared.freed_bytes,
            stats: overview.stats,
        })
    })
    .await
    .map_err(|e| format!("clear_peer_cache task failed: {e}"))?
}

#[tauri::command]
async fn unquarantine_hash(hash: String) -> Result<GlamourSettings, String> {
    let hash_for_live = hash.clone();
    let updated = tokio::task::spawn_blocking(move || -> Result<GlamourSettings, String> {
        let config_dir = default_config_dir();
        mod_overview::unquarantine_hash(&config_dir, &hash)
            .map_err(|e| format!("failed to unquarantine hash: {e}"))?;
        Ok(GlamourSettings::load_or_default(
            &config_dir.join("settings.json"),
        ))
    })
    .await
    .map_err(|e| format!("unquarantine_hash task failed: {e}"))??;

    if let Ok(cmd) = serde_json::to_value(UiCommand::UnquarantineHash {
        hash: Some(hash_for_live),
    }) {
        let _ = runtime_status::forward_live_command(&cmd).await;
    }

    Ok(updated)
}

#[tauri::command]
async fn add_trusted_peer(
    peer_id: String,
    nickname: Option<String>,
) -> Result<GlamourSettings, String> {
    let config_dir = default_config_dir();
    mod_overview::add_trusted_peer(&config_dir, &peer_id, nickname.as_deref())
        .await
        .map(|res| res.settings)
        .map_err(|e| format!("failed to add trusted peer: {e}"))
}

#[tauri::command]
async fn remove_trusted_peer(peer_id: String) -> Result<GlamourSettings, String> {
    let config_dir = default_config_dir();
    mod_overview::remove_trusted_peer(&config_dir, &peer_id)
        .await
        .map_err(|e| format!("failed to remove trusted peer: {e}"))?;
    Ok(GlamourSettings::load_or_default(
        &config_dir.join("settings.json"),
    ))
}

#[tauri::command]
async fn run_health_check(
    app: tauri::AppHandle,
    check_network: bool,
) -> Result<HealthCheckReport, String> {
    let opts = HealthCheckOptions {
        check_network,
        resource_dir: bundled_runtime_dir(&app),
        ..HealthCheckOptions::default()
    };
    Ok(health::run_health_check(opts).await)
}

#[tauri::command]
async fn run_health_remediation(
    app: tauri::AppHandle,
    action_id: String,
    auto_restart_steam: Option<bool>,
    check_network: Option<bool>,
) -> Result<HealthRemediationResponse, String> {
    let resource_dir = bundled_runtime_dir(&app);
    let action_for_task = action_id.clone();
    let restart = auto_restart_steam.unwrap_or(false);
    let net_check = check_network.unwrap_or(true);

    let outcome = tokio::task::spawn_blocking(move || {
        let _guard = RUNTIME_SYNC_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        health::run_remediation(
            &action_for_task,
            RemediationOptions {
                resource_dir,
                auto_restart_steam: restart,
                ..RemediationOptions::default()
            },
        )
    })
    .await
    .map_err(|e| format!("run_health_remediation task failed: {e}"))?
    .map_err(|e| e.to_string())?;

    if action_id == "clear_quarantine"
        && outcome.ok
        && let Ok(cmd) = serde_json::to_value(UiCommand::UnquarantineHash { hash: None })
    {
        let _ = runtime_status::forward_live_command(&cmd).await;
    }

    let health_resource_dir = bundled_runtime_dir(&app);
    let report = health::run_health_check(HealthCheckOptions {
        check_network: net_check,
        resource_dir: health_resource_dir,
        ..HealthCheckOptions::default()
    })
    .await;

    Ok(HealthRemediationResponse {
        action_id: outcome.action_id,
        ok: outcome.ok,
        needs_steam_restart: outcome.needs_steam_restart,
        message: outcome.message,
        report,
    })
}

#[tauri::command]
async fn check_for_updates() -> Result<UpdateCheckResult, String> {
    updater::check_for_updates(branding::APP_VERSION, None)
        .await
        .map_err(|e| format!("update check failed: {e}"))
}

#[tauri::command]
async fn get_recent_logs(max_lines: Option<usize>) -> Result<Vec<String>, String> {
    let limit = max_lines.unwrap_or(200).clamp(1, 2000);
    tokio::task::spawn_blocking(move || runtime_status::read_recent_logs(limit))
        .await
        .map_err(|e| format!("get_recent_logs task failed: {e}"))
}

#[tauri::command]
async fn open_folder(app: tauri::AppHandle, target: String) -> Result<(), String> {
    let path = tokio::task::spawn_blocking(move || match target.as_str() {
        "library" => {
            let dir = default_config_dir().join("library");
            let _ = std::fs::create_dir_all(&dir);
            Ok(dir)
        }
        "addons" => {
            let citadel = resolve_citadel_dir()
                .ok_or_else(|| "Deadlock game/citadel directory not found".to_string())?;
            let addons = citadel.join("addons");
            let _ = std::fs::create_dir_all(&addons);
            Ok(addons)
        }
        "logs" => {
            let dir = branding::runtime_state_dir();
            let _ = std::fs::create_dir_all(&dir);
            Ok(dir)
        }
        "config" => {
            let dir = default_config_dir();
            let _ = std::fs::create_dir_all(&dir);
            Ok(dir)
        }
        "install" => {
            let dir = branding::canonical_runtime_prefix();
            let _ = std::fs::create_dir_all(&dir);
            Ok(dir)
        }
        other => Err(format!("unknown folder target: {other}")),
    })
    .await
    .map_err(|e| format!("open_folder task failed: {e}"))??;

    #[cfg(target_os = "linux")]
    if std::env::var_os("APPDIR").is_some()
        || GLAMOUR_SET_DMABUF_DISABLE.load(Ordering::Relaxed)
    {
        let mut cmd = Command::new("xdg-open");
        scrub_glamour_child_env(&mut cmd);
        let mut child = cmd
            .arg(&path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("failed to open folder: {e}"))?;
        let _ = std::thread::spawn(move || {
            let _ = child.wait();
        });
        return Ok(());
    }

    app.opener()
        .open_path(path.to_string_lossy().into_owned(), None::<&str>)
        .map_err(|e| format!("failed to open folder: {e}"))
}

#[tauri::command]
async fn open_external_url(app: tauri::AppHandle, url: String) -> Result<(), String> {
    let trimmed = url.trim();
    if !is_valid_external_https_url(trimmed) {
        return Err("refused to open unsupported URL (only valid https:// URLs are allowed)".to_string());
    }
    #[cfg(target_os = "linux")]
    if std::env::var_os("APPDIR").is_some()
        || GLAMOUR_SET_DMABUF_DISABLE.load(Ordering::Relaxed)
    {
        let mut cmd = Command::new("xdg-open");
        scrub_glamour_child_env(&mut cmd);
        let mut child = cmd
            .arg(trimmed)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("failed to open URL: {e}"))?;
        let _ = std::thread::spawn(move || {
            let _ = child.wait();
        });
        return Ok(());
    }
    app.opener()
        .open_url(trimmed, None::<&str>)
        .map_err(|e| format!("failed to open URL: {e}"))
}

#[tauri::command]
async fn get_local_deadlock_fonts() -> Result<Vec<LocalDeadlockFont>, String> {
    tokio::task::spawn_blocking(|| {
        let steam_root = steam_vdf::discover_steam_root();
        let Some(citadel_dir) =
            steam_vdf::resolve_existing_citadel_dir(None, steam_root.as_deref())
        else {
            return Vec::new();
        };
        let fonts_dir = citadel_dir.join("panorama").join("fonts");
        if !fonts_dir.is_dir() {
            return Vec::new();
        }

        let mut loaded = Vec::with_capacity(LOCAL_DEADLOCK_FONTS.len());
        for &(filename, family, weight, style, mime) in LOCAL_DEADLOCK_FONTS {
            let path = fonts_dir.join(filename);
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_LOCAL_FONT_BYTES {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let data_base64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            loaded.push(LocalDeadlockFont {
                family: family.to_string(),
                weight: weight.to_string(),
                style: style.to_string(),
                mime: mime.to_string(),
                data_base64,
            });
        }
        loaded
    })
    .await
    .map_err(|e| format!("get_local_deadlock_fonts task failed: {e}"))
}

#[tauri::command]
async fn copy_text(text: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        #[cfg(target_os = "linux")]
        let candidates: &[(&str, &[&str])] = &[
            ("wl-copy", &[]),
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
        ];
        #[cfg(target_os = "macos")]
        let candidates: &[(&str, &[&str])] = &[("pbcopy", &[])];
        #[cfg(target_os = "windows")]
        let candidates: &[(&str, &[&str])] = &[("clip.exe", &[])];

        for &(bin, args) in candidates {
            let mut cmd = Command::new(bin);
            cmd.args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            #[cfg(target_os = "linux")]
            scrub_glamour_child_env(&mut cmd);
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
            if let Ok(mut child) = cmd.spawn() {
                if let Some(mut stdin) = child.stdin.take() {
                    #[cfg(target_os = "windows")]
                    {
                        // Write UTF-16LE with BOM so clip.exe preserves non-ASCII characters
                        // regardless of the active Windows OEM codepage.
                        let mut wide = Vec::with_capacity(2 + text.len() * 2);
                        wide.extend_from_slice(&[0xFF, 0xFE]);
                        for unit in text.encode_utf16() {
                            wide.extend_from_slice(&unit.to_le_bytes());
                        }
                        let _ = stdin.write_all(&wide);
                    }
                    #[cfg(not(target_os = "windows"))]
                    {
                        let _ = stdin.write_all(text.as_bytes());
                    }
                }
                if child.wait().is_ok_and(|s| s.success()) {
                    return Ok(());
                }
            }
        }
        Err("no system clipboard utility succeeded".to_string())
    })
    .await
    .map_err(|e| format!("copy_text task failed: {e}"))?
}

const WINDOW_VISIBLE_EVENT: &str = "glamour://window-visible";

fn emit_window_visible(window: &tauri::WebviewWindow, visible: bool) {
    let _ = window.emit(WINDOW_VISIBLE_EVENT, visible);
}

#[tauri::command]
fn is_window_visible(window: tauri::WebviewWindow) -> bool {
    window.is_visible().unwrap_or(true) && !window.is_minimized().unwrap_or(false)
}

#[tauri::command]
async fn step_aside_for_game(app: tauri::AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window("main")
        && window.minimize().is_ok()
        && window.is_minimized().unwrap_or(false)
    {
        emit_window_visible(&window, false);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Tray, Single-Instance & Steam-Session Auto-Close Lifecycle
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct LaunchMode {
    steam_session: bool,
    start_minimized: bool,
    agent_pid: Option<u32>,
}

impl LaunchMode {
    fn from_args<I, S>(args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut mode = Self::default();
        let mut iter = args.into_iter().skip(1);
        while let Some(raw) = iter.next() {
            let arg = raw.as_ref();
            if arg == "--steam-session" {
                mode.steam_session = true;
            } else if arg == "--minimized" || arg == "--tray" {
                mode.start_minimized = true;
            } else if let Some(pid_str) = arg.strip_prefix("--agent-pid=") {
                if let Ok(pid) = pid_str.trim().parse::<u32>()
                    && pid > 0
                {
                    mode.agent_pid = Some(pid);
                }
            } else if arg == "--agent-pid"
                && let Some(next_val) = iter.next()
                && let Ok(pid) = next_val.as_ref().trim().parse::<u32>()
                && pid > 0
            {
                mode.agent_pid = Some(pid);
            }
        }
        if mode.steam_session {
            mode.start_minimized = true;
        }
        mode
    }
}

struct LifecycleState {
    steam_session: AtomicBool,
    tray_available: AtomicBool,
    exiting: AtomicBool,
    agent_pid: AtomicU32,
}

fn show_and_focus_main(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        emit_window_visible(&window, true);
    }
}

fn toggle_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let is_visible = window.is_visible().unwrap_or(false);
        let is_minimized = window.is_minimized().unwrap_or(false);
        if is_visible && !is_minimized {
            let _ = window.hide();
            emit_window_visible(&window, false);
        } else {
            let _ = window.show();
            let _ = window.unminimize();
            let _ = window.set_focus();
            emit_window_visible(&window, true);
        }
    }
}

fn setup_system_tray(app: &tauri::App, steam_session: bool) -> bool {
    let Ok(show_item) = MenuItemBuilder::with_id(MENU_SHOW_ID, "Show Glamour").build(app) else {
        return false;
    };
    let Ok(quit_item) = MenuItemBuilder::with_id(MENU_QUIT_ID, "Quit Glamour").build(app) else {
        return false;
    };
    let Ok(menu) = MenuBuilder::new(app)
        .item(&show_item)
        .separator()
        .item(&quit_item)
        .build()
    else {
        return false;
    };

    let tooltip = if steam_session {
        "Glamour — Active with Deadlock"
    } else {
        "Glamour"
    };

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip(tooltip)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            MENU_SHOW_ID => show_and_focus_main(app),
            MENU_QUIT_ID => {
                if let Some(state) = app.try_state::<LifecycleState>() {
                    state.exiting.store(true, Ordering::Relaxed);
                }
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle_main_window(tray.app_handle());
            }
        });

    if let Ok(icon) = TauriImage::from_bytes(TRAY_ICON_PNG) {
        builder = builder.icon(icon);
    } else if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    builder.build(app).is_ok()
}

fn spawn_steam_session_watcher(app: tauri::AppHandle, initial_agent_pid: Option<u32>) {
    tauri::async_runtime::spawn(async move {
        // Brief startup grace so glamour-agent and runtime.json finish initializing.
        tokio::time::sleep(Duration::from_secs(3)).await;

        let mut saw_beacon = initial_agent_pid.is_some();
        let mut ticks_without_beacon: u32 = 0;

        loop {
            let watched_pid = if let Some(state) = app.try_state::<LifecycleState>() {
                if state.exiting.load(Ordering::Relaxed)
                    || !state.steam_session.load(Ordering::Relaxed)
                {
                    return;
                }
                let p = state.agent_pid.load(Ordering::Relaxed);
                if p > 0 { Some(p) } else { initial_agent_pid }
            } else {
                initial_agent_pid
            };

            let session_alive = tokio::task::spawn_blocking(move || {
                if let Some(pid) = watched_pid {
                    if runtime_status::is_glamour_agent_pid(pid) {
                        return (true, true);
                    }
                    // Original agent exited; check if another live agent took over immediately.
                    if let Some(beacon) = runtime_status::read_live_beacon()
                        && beacon.pid != pid
                        && runtime_status::is_glamour_agent_pid(beacon.pid)
                    {
                        return (true, true);
                    }
                    return (false, true);
                }
                let beacon_alive = runtime_status::read_live_beacon().is_some();
                (beacon_alive, beacon_alive)
            })
            .await
            .unwrap_or((true, false));

            if session_alive.1 {
                saw_beacon = true;
            }

            if saw_beacon && !session_alive.0 {
                // Confirm after a 1-second settle before exiting so rapid restarts aren't cut short.
                tokio::time::sleep(Duration::from_secs(1)).await;
                let settle_pid = app
                    .try_state::<LifecycleState>()
                    .map(|s| s.agent_pid.load(Ordering::Relaxed))
                    .filter(|&p| p > 0)
                    .or(watched_pid);
                let still_dead = tokio::task::spawn_blocking(move || {
                    if let Some(pid) = settle_pid
                        && runtime_status::is_glamour_agent_pid(pid)
                    {
                        return false;
                    }
                    runtime_status::read_live_beacon().is_none()
                })
                .await
                .unwrap_or(true);

                if still_dead {
                    if let Some(state) = app.try_state::<LifecycleState>() {
                        if !state.steam_session.load(Ordering::Relaxed) {
                            return;
                        }
                        state.exiting.store(true, Ordering::Relaxed);
                    }
                    app.exit(0);
                    return;
                }
            } else if !saw_beacon {
                ticks_without_beacon += 1;
                // If Deadlock failed to launch within ~60s and the user never opened the window, exit cleanly.
                if ticks_without_beacon >= 40 {
                    let window_visible = app
                        .get_webview_window("main")
                        .and_then(|w| w.is_visible().ok())
                        .unwrap_or(false);
                    if !window_visible {
                        if let Some(state) = app.try_state::<LifecycleState>() {
                            state.exiting.store(true, Ordering::Relaxed);
                        }
                        app.exit(0);
                        return;
                    }
                }
            }

            tokio::time::sleep(Duration::from_millis(1500)).await;
        }
    });
}

// ---------------------------------------------------------------------------
// Application Bootstrap
// ---------------------------------------------------------------------------

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let launch_mode = LaunchMode::from_args(std::env::args());

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            let incoming = LaunchMode::from_args(argv);
            if incoming.steam_session
                && let Some(pid) = incoming.agent_pid
                && let Some(state) = app.try_state::<LifecycleState>()
            {
                state.agent_pid.store(pid, Ordering::Relaxed);
            }
            // If Steam launches Glamour while it's already running, never steal focus over Deadlock.
            if !incoming.steam_session && !incoming.start_minimized {
                // User manually launched Glamour: promote out of auto-closing Steam session mode.
                if let Some(state) = app.try_state::<LifecycleState>() {
                    state.steam_session.store(false, Ordering::Relaxed);
                }
                show_and_focus_main(app);
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(LifecycleState {
            steam_session: AtomicBool::new(launch_mode.steam_session),
            tray_available: AtomicBool::new(false),
            exiting: AtomicBool::new(false),
            agent_pid: AtomicU32::new(launch_mode.agent_pid.unwrap_or(0)),
        })
        .setup(move |app| {
            // Keep installed runtime prefix pointing at this executable (handles moved AppImages/upgrades)
            // and silently refresh an already-installed runtime prefix when bundled agent, launcher
            // scripts, or Panorama UI files change.
            let startup_resource_dir = bundled_runtime_dir(app.handle());
            let _ = std::thread::Builder::new()
                .name("glamour-runtime-sync".into())
                .spawn(move || {
                    sync_runtime_prefix_serialized(startup_resource_dir.as_deref());
                });

            let tray_ok = setup_system_tray(app, launch_mode.steam_session);
            if let Some(state) = app.try_state::<LifecycleState>() {
                state.tray_available.store(tray_ok, Ordering::Relaxed);
            }

            if let Some(window) = app.get_webview_window("main") {
                if launch_mode.start_minimized {
                    if !tray_ok {
                        // Fallback for minimal Linux WMs with no system tray: open minimized, unfocused.
                        let _ = window.show();
                        let _ = window.minimize();
                    }
                } else {
                    let _ = window.show();
                    let _ = window.set_focus();
                }
            }

            if launch_mode.steam_session {
                spawn_steam_session_watcher(app.handle().clone(), launch_mode.agent_pid);
            }

            Ok(())
        })
        .on_window_event(|window, event| match event {
            tauri::WindowEvent::Focused(true) => {
                let _ = window.emit(WINDOW_VISIBLE_EVENT, true);
            }
            tauri::WindowEvent::Resized(_) => {
                let visible = window.is_visible().unwrap_or(true)
                    && !window.is_minimized().unwrap_or(false);
                let _ = window.emit(WINDOW_VISIBLE_EVENT, visible);
            }
            tauri::WindowEvent::CloseRequested { api, .. } => {
                if let Some(state) = window.app_handle().try_state::<LifecycleState>()
                    && state.steam_session.load(Ordering::Relaxed)
                    && state.tray_available.load(Ordering::Relaxed)
                    && !state.exiting.load(Ordering::Relaxed)
                {
                    // During a Steam-launched Deadlock session, closing the window tucks it back into
                    // the tray; Glamour still exits automatically once Deadlock closes.
                    api.prevent_close();
                    let _ = window.hide();
                    let _ = window.emit(WINDOW_VISIBLE_EVENT, false);
                }
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            get_app_info,
            get_live_status,
            get_steam_discovery,
            setup_steam_one_click,
            uninstall_one_click,
            launch_deadlock,
            get_wardrobe_overview,
            get_hero_portrait_data_url,
            select_hero_slot,
            select_global_pack,
            set_hero_sharing,
            set_peer_override,
            update_settings,
            import_vpk_file,
            clear_peer_cache,
            unquarantine_hash,
            add_trusted_peer,
            remove_trusted_peer,
            run_health_check,
            run_health_remediation,
            check_for_updates,
            get_recent_logs,
            open_folder,
            open_external_url,
            get_local_deadlock_fonts,
            copy_text,
            is_window_visible,
            step_aside_for_game,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Glamour desktop application");
}

#[cfg(test)]
mod tests {
    use super::{LaunchMode, audio_restart_pending, env_flag_enabled_value, is_valid_external_https_url};

    #[test]
    fn audio_restart_pending_reads_the_live_snapshot() {
        use serde_json::json;
        assert!(audio_restart_pending(Some(&json!({ "audioRestartPending": true }))));
        assert!(audio_restart_pending(Some(&json!({ "audio_restart_pending": true }))));
        assert!(!audio_restart_pending(Some(&json!({ "audioRestartPending": false }))));
        assert!(!audio_restart_pending(Some(&json!({ "audioRestartPending": "false" }))));
        assert!(!audio_restart_pending(Some(&json!({}))));
        assert!(!audio_restart_pending(None));
    }

    #[test]
    fn validates_external_https_urls_strictly() {
        assert!(is_valid_external_https_url("https://github.com/rndaom/glamour"));
        assert!(is_valid_external_https_url("https://winfsp.dev/rel/"));
        assert!(!is_valid_external_https_url("http://github.com/rndaom/glamour"));
        assert!(!is_valid_external_https_url("file:///etc/passwd"));
        assert!(!is_valid_external_https_url("javascript:alert(1)"));
        assert!(!is_valid_external_https_url("https://"));
        assert!(!is_valid_external_https_url("https://example.com/a b"));
        assert!(!is_valid_external_https_url("https://example.com/\nfoo"));
    }

    #[test]
    fn parses_software_renderer_env_flags() {
        assert!(!env_flag_enabled_value(None));
        assert!(!env_flag_enabled_value(Some("")));
        assert!(!env_flag_enabled_value(Some("0")));
        assert!(!env_flag_enabled_value(Some(" false ")));
        assert!(env_flag_enabled_value(Some("1")));
        assert!(env_flag_enabled_value(Some("true")));
    }

    #[test]
    fn parses_manual_and_steam_session_cli_flags() {
        assert_eq!(
            LaunchMode::from_args(["glamour"]),
            LaunchMode {
                steam_session: false,
                start_minimized: false,
                agent_pid: None,
            }
        );
        assert_eq!(
            LaunchMode::from_args(["glamour", "--steam-session", "--minimized", "--agent-pid", "4242"]),
            LaunchMode {
                steam_session: true,
                start_minimized: true,
                agent_pid: Some(4242),
            }
        );
        assert_eq!(
            LaunchMode::from_args(["glamour", "--tray", "--agent-pid=9001"]),
            LaunchMode {
                steam_session: false,
                start_minimized: true,
                agent_pid: Some(9001),
            }
        );
    }
}
