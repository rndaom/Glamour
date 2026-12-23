//! 1-click runtime provisioning, Steam Launch Options enablement, and clean uninstall.

use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use glamour_agent::config::{default_cache_dir, default_config_dir};
use glamour_agent::identity::unix_now_secs;

use crate::branding::{
    APP_NAME, APP_VERSION, DEADLOCK_APP_ID, agent_binary_filename, canonical_runtime_prefix,
    canonicalize_clean, expected_launcher_path, runtime_state_dir, strip_windows_verbatim_prefix,
};
use crate::steam_vdf::{
    PatchLocalConfigResult, SteamAccount, compose_launch_options,
    discover_steam_accounts_for_launcher, discover_steam_root, is_steam_running,
    launcher_matches_expected, launch_steam, normalize_cmp_path, patch_localconfig_file,
    request_steam_shutdown, resolve_existing_citadel_dir, strip_launch_options,
};
use crate::{Error, Result};

static SYNC_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Filename stored inside the runtime prefix pointing at the installed Glamour desktop binary
/// (e.g. AppImage path on Linux or `Glamour.exe` on Windows) so Steam launchers can spawn it
/// silently in the tray alongside Deadlock.
pub const DESKTOP_APP_PATH_FILE: &str = "desktop-app-path.txt";

/// Detects a persistent installed path for the current Glamour desktop executable (if running
/// from the desktop app rather than a test runner or ephemeral FUSE mount).
pub fn detect_persistent_desktop_binary() -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    if let Some(appimage) = std::env::var_os("APPIMAGE") {
        let p = PathBuf::from(appimage);
        if p.is_file() {
            return Some(p);
        }
    }

    let exe = strip_windows_verbatim_prefix(&std::env::current_exe().ok()?);
    let exe_str = exe.to_string_lossy();
    if exe_str.contains("/.mount_") || exe_str.contains("/deps/") || exe_str.contains("\\deps\\") {
        return None;
    }
    let stem = exe.file_stem()?.to_string_lossy().to_ascii_lowercase();
    if stem == "glamour" {
        Some(exe)
    } else {
        None
    }
}

/// Records the current Glamour desktop executable path into `<prefix>/desktop-app-path.txt`
/// whenever a persistent desktop binary is detected and `prefix` already exists.
pub fn record_desktop_binary_path(prefix: &Path) -> Option<PathBuf> {
    if !prefix.is_dir() {
        return None;
    }
    let bin = detect_persistent_desktop_binary()?;
    let dest = prefix.join(DESKTOP_APP_PATH_FILE);
    let mut payload = bin.to_string_lossy().into_owned();
    payload.push('\n');
    write_bytes_atomic(&dest, payload.as_bytes(), false).ok()?;
    Some(dest)
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeBundlePaths {
    pub agent_bin: PathBuf,
    pub panorama_files_dir: PathBuf,
    pub panorama_manifest: Option<PathBuf>,
    pub launcher_dir: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncPrefixResult {
    pub prefix: PathBuf,
    pub agent_bin: PathBuf,
    pub launcher_path: PathBuf,
    pub panorama_dir: PathBuf,
    pub config_dir: PathBuf,
    pub library_dir: PathBuf,
    pub files_copied: usize,
    pub installed_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InstalledBundleMeta {
    pub version: String,
    pub synced_at_epoch_s: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupRequest {
    pub resource_dir: Option<PathBuf>,
    pub steam_root: Option<PathBuf>,
    pub prefix: Option<PathBuf>,
    pub citadel_dir: Option<PathBuf>,
    pub config_dir: Option<PathBuf>,
    pub server_url: Option<String>,
    pub bridge_url: Option<String>,
    #[serde(default)]
    pub account_ids: Vec<String>,
    #[serde(default)]
    pub auto_restart_steam: bool,
    #[serde(default = "default_true")]
    pub relaunch_steam_after_patch: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupStatus {
    Configured,
    SteamRunning,
    NoSteamAccounts,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupResult {
    pub status: SetupStatus,
    pub sync: SyncPrefixResult,
    pub steam_restarted: bool,
    pub patched_accounts: Vec<PatchLocalConfigResult>,
    pub accounts: Vec<SteamAccount>,
    pub manual_launch_options: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UninstallRequest {
    pub steam_root: Option<PathBuf>,
    pub prefix: Option<PathBuf>,
    pub citadel_dir: Option<PathBuf>,
    pub config_dir: Option<PathBuf>,
    pub cache_dir: Option<PathBuf>,
    #[serde(default)]
    pub account_ids: Vec<String>,
    #[serde(default)]
    pub auto_restart_steam: bool,
    #[serde(default = "default_true")]
    pub relaunch_steam_after_patch: bool,
    #[serde(default = "default_true")]
    pub remove_runtime_prefix: bool,
    #[serde(default)]
    pub purge_user_data: bool,
}

impl Default for UninstallRequest {
    fn default() -> Self {
        Self {
            steam_root: None,
            prefix: None,
            citadel_dir: None,
            config_dir: None,
            cache_dir: None,
            account_ids: Vec::new(),
            auto_restart_steam: false,
            relaunch_steam_after_patch: true,
            remove_runtime_prefix: true,
            purge_user_data: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UninstallStatus {
    Uninstalled,
    SteamRunning,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UninstallResult {
    pub status: UninstallStatus,
    pub steam_restarted: bool,
    pub patched_accounts: Vec<PatchLocalConfigResult>,
    pub gameinfo_cleaned: bool,
    pub prefix_removed: bool,
    pub user_data_purged: bool,
    #[serde(default)]
    pub removed_paths: Vec<PathBuf>,
    pub accounts: Vec<SteamAccount>,
    pub message: String,
}

/// Folders where each package format keeps the bundled runtime, relative to the app binary.
fn packaged_roots(exe_dir: &Path) -> Vec<PathBuf> {
    let mut roots = vec![
        exe_dir.to_path_buf(),
        exe_dir.join("runtime"),
        exe_dir.join("resources"),
        exe_dir.join("resources").join("runtime"),
    ];
    if let Some(parent_dir) = exe_dir.parent() {
        // Portable Linux tarballs place the binary in `<pkg>/bin/glamour` and bundled runtime
        // assets in `<pkg>/resources/runtime/`.
        roots.push(parent_dir.join("resources"));
        roots.push(parent_dir.join("resources").join("runtime"));
        // AppImage, deb and rpm use `usr/bin/glamour` and `usr/lib/Glamour/runtime/`.
        roots.push(parent_dir.join("lib").join(APP_NAME).join("runtime"));
    }
    roots
}

/// Locates bundled `glamour-agent(.exe)`, `panorama/dist/files`, `panorama/dist/manifest.json`,
/// and `launcher/` either inside the Tauri resource dir, adjacent to the current binary, or
/// inside a dev workspace.
pub fn discover_bundled_resources(resource_dir: Option<&Path>) -> Result<RuntimeBundlePaths> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut push_root = |p: PathBuf| {
        let clean = strip_windows_verbatim_prefix(&p);
        if !roots.contains(&clean) {
            roots.push(clean);
        }
    };

    if let Some(res) = resource_dir {
        push_root(res.to_path_buf());
        push_root(res.join("runtime"));
        push_root(res.join("resources"));
        push_root(res.join("resources").join("runtime"));
        push_root(res.join("bundle"));
    }

    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        for root in packaged_roots(exe_dir) {
            push_root(root);
        }
        #[cfg(debug_assertions)]
        for anc in exe_dir.ancestors().skip(1).take(6) {
            push_root(anc.to_path_buf());
        }
    }

    #[cfg(debug_assertions)]
    if let Ok(cwd) = std::env::current_dir() {
        for anc in cwd.ancestors().take(6) {
            push_root(anc.to_path_buf());
        }
    }

    // Prefer a single coherent bundle root containing all 3 components before mixing across roots.
    for root in &roots {
        let slice = std::slice::from_ref(root);
        if let (Some(agent_bin), Some(panorama_files_dir), Some(launcher_dir)) = (
            find_agent_bin(slice),
            find_panorama_files_dir(slice),
            find_launcher_dir(slice),
        ) {
            let panorama_manifest = panorama_files_dir
                .parent()
                .map(|p| p.join("manifest.json"))
                .filter(|m| m.is_file());
            return Ok(RuntimeBundlePaths {
                agent_bin,
                panorama_files_dir,
                panorama_manifest,
                launcher_dir,
            });
        }
    }

    let agent_bin = find_agent_bin(&roots).ok_or_else(|| {
        Error::BundleNotFound(format!(
            "Could not locate bundled {}. Build glamour-agent or reinstall Glamour.",
            agent_binary_filename()
        ))
    })?;

    let panorama_files_dir = find_panorama_files_dir(&roots).ok_or_else(|| {
        Error::BundleNotFound(
            "Could not locate bundled panorama/dist/files directory.".into(),
        )
    })?;

    let panorama_manifest = panorama_files_dir
        .parent()
        .map(|p| p.join("manifest.json"))
        .filter(|m| m.is_file());

    let launcher_dir = find_launcher_dir(&roots).ok_or_else(|| {
        Error::BundleNotFound(
            "Could not locate bundled launcher scripts (glamour-launch.sh / glamour-launch.cmd)."
                .into(),
        )
    })?;

    Ok(RuntimeBundlePaths {
        agent_bin,
        panorama_files_dir,
        panorama_manifest,
        launcher_dir,
    })
}

fn find_agent_bin(roots: &[PathBuf]) -> Option<PathBuf> {
    let bin_name = agent_binary_filename();
    let sidecar_names: &[&str] = if cfg!(target_os = "windows") {
        &[
            "glamour-agent.exe",
            "glamour-agent-x86_64-pc-windows-msvc.exe",
            "glamour-agent-x86_64-pc-windows-gnu.exe",
        ]
    } else {
        &[
            "glamour-agent",
            "glamour-agent-x86_64-unknown-linux-gnu",
            "glamour-agent-x86_64-unknown-linux-musl",
        ]
    };

    for root in roots {
        for rel_dir in ["", "bin", "binaries", "target/release", "target/debug"] {
            let base = if rel_dir.is_empty() {
                root.clone()
            } else {
                root.join(rel_dir)
            };
            let direct = base.join(bin_name);
            if direct.is_file() {
                return Some(direct);
            }
            for sidecar in sidecar_names {
                let p = base.join(sidecar);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    None
}

fn find_panorama_files_dir(roots: &[PathBuf]) -> Option<PathBuf> {
    for root in roots {
        for rel in ["panorama/dist/files", "panorama/files", "dist/files"] {
            let cand = root.join(rel);
            if cand.is_dir() {
                return Some(cand);
            }
        }
    }
    None
}

fn find_launcher_dir(roots: &[PathBuf]) -> Option<PathBuf> {
    for root in roots {
        for cand in [root.join("launcher"), root.clone()] {
            #[cfg(target_os = "windows")]
            let ok = cand.join("glamour-launch.cmd").is_file()
                && cand.join("glamour-launch.ps1").is_file();
            #[cfg(not(target_os = "windows"))]
            let ok = cand.join("glamour-launch.sh").is_file();
            if ok {
                return Some(cand);
            }
        }
    }
    None
}

/// Copies `glamour-agent(.exe)`, compiled Panorama UI assets, and stamped Steam launcher scripts
/// into `prefix`, creating `<config_dir>/library/`.
pub fn sync_runtime_prefix(
    bundle: &RuntimeBundlePaths,
    prefix: &Path,
    citadel_dir: Option<&Path>,
    config_dir: &Path,
    server_url: Option<&str>,
    bridge_url: Option<&str>,
) -> Result<SyncPrefixResult> {
    std::fs::create_dir_all(prefix)?;
    let prefix_abs = canonicalize_clean(prefix);
    let default_cfg = default_config_dir();
    let default_cfg_pre = canonicalize_clean(&default_cfg);
    let config_abs_pre = canonicalize_clean(config_dir);
    if normalize_cmp_path(&config_abs_pre) == normalize_cmp_path(&default_cfg_pre) {
        let _ = glamour_agent::config::migrate_legacy_synclock_config_if_needed(config_dir);
    }
    let library_dir = config_dir.join("library");
    std::fs::create_dir_all(&library_dir)?;
    let default_cfg_abs = canonicalize_clean(&default_cfg);
    let config_abs = canonicalize_clean(config_dir);
    let custom_config_dir = (normalize_cmp_path(&config_abs)
        != normalize_cmp_path(&default_cfg_abs))
    .then_some(config_abs.as_path());
    let citadel_clean = citadel_dir.map(strip_windows_verbatim_prefix);

    let mut files_copied = 0usize;

    // 1. Install glamour-agent binary atomically (avoids ETXTBSY on Linux and locked-exe errors on Windows).
    let installed_agent = prefix_abs.join(agent_binary_filename());
    #[cfg(target_os = "windows")]
    {
        let stale_old = prefix_abs.join(format!("{}.old", agent_binary_filename()));
        let _ = std::fs::remove_file(&stale_old);
    }
    if normalize_cmp_path(&canonicalize_clean(&bundle.agent_bin))
        != normalize_cmp_path(&canonicalize_clean(&installed_agent))
        && copy_agent_binary_safe(&bundle.agent_bin, &installed_agent)?
    {
        files_copied += 1;
    }

    // 2. Sync panorama/dist/files/ atomically via a sibling staging directory.
    let panorama_dest = prefix_abs.join("panorama").join("dist").join("files");
    if normalize_cmp_path(&canonicalize_clean(&bundle.panorama_files_dir))
        != normalize_cmp_path(&canonicalize_clean(&panorama_dest))
    {
        files_copied += sync_dir_atomic(&bundle.panorama_files_dir, &panorama_dest)?;
    }

    let manifest_dest = prefix_abs
        .join("panorama")
        .join("dist")
        .join("manifest.json");
    if let Some(manifest_src) = &bundle.panorama_manifest
        && manifest_src.is_file()
    {
        if normalize_cmp_path(&canonicalize_clean(manifest_src))
            != normalize_cmp_path(&canonicalize_clean(&manifest_dest))
        {
            copy_file_atomic(manifest_src, &manifest_dest, false)?;
            files_copied += 1;
        }
    } else if manifest_dest.exists() {
        let _ = std::fs::remove_file(&manifest_dest);
    }

    // 3. Stamp launcher scripts for current OS.
    let launcher_path = expected_launcher_path(&prefix_abs);
    #[cfg(not(target_os = "windows"))]
    {
        let sh_src = bundle.launcher_dir.join("glamour-launch.sh");
        let raw_sh = std::fs::read_to_string(&sh_src)?;
        let stamped = stamp_linux_launcher_script(
            &raw_sh,
            &installed_agent,
            &panorama_dest,
            citadel_clean.as_deref(),
            custom_config_dir,
            server_url,
            bridge_url,
        );
        write_bytes_atomic(&launcher_path, stamped.as_bytes(), true)?;
        files_copied += 1;
    }

    #[cfg(target_os = "windows")]
    {
        let cmd_src = bundle.launcher_dir.join("glamour-launch.cmd");
        let ps1_src = bundle.launcher_dir.join("glamour-launch.ps1");
        if normalize_cmp_path(&canonicalize_clean(&cmd_src))
            != normalize_cmp_path(&canonicalize_clean(&launcher_path))
        {
            copy_file_atomic(&cmd_src, &launcher_path, false)?;
            files_copied += 1;
        }

        let raw_ps1 = std::fs::read_to_string(&ps1_src)?;
        let stamped_ps1 = stamp_windows_launcher_ps1(
            &raw_ps1,
            &installed_agent,
            &panorama_dest,
            citadel_clean.as_deref(),
            custom_config_dir,
            server_url,
            bridge_url,
        );
        let ps1_dest = prefix_abs.join("glamour-launch.ps1");
        let mut ps1_bytes = Vec::with_capacity(stamped_ps1.len() + 3);
        if !stamped_ps1.starts_with('\u{FEFF}') {
            // UTF-8 BOM ensures Windows PowerShell 5.1 reads non-ASCII paths as UTF-8.
            ps1_bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
        }
        ps1_bytes.extend_from_slice(stamped_ps1.as_bytes());
        write_bytes_atomic(&ps1_dest, &ps1_bytes, false)?;
        files_copied += 1;
    }

    // 4. Record installed desktop binary path (for silent Steam-session tray companion) and bundle metadata.
    let _ = record_desktop_binary_path(&prefix_abs);
    let meta = InstalledBundleMeta {
        version: APP_VERSION.to_string(),
        synced_at_epoch_s: unix_now_secs(),
    };
    let meta_json = serde_json::to_vec_pretty(&meta)?;
    write_bytes_atomic(&prefix_abs.join("glamour-bundle.json"), &meta_json, false)?;

    Ok(SyncPrefixResult {
        prefix: prefix_abs,
        agent_bin: installed_agent,
        launcher_path,
        panorama_dir: panorama_dest,
        config_dir: config_abs.clone(),
        library_dir: config_abs.join("library"),
        files_copied,
        installed_version: APP_VERSION.to_string(),
    })
}

/// Returns `true` when `prefix` is missing runtime files, has a different bundle version, or
/// contains stale `glamour-agent` / Panorama UI files compared to `bundle`.
pub fn runtime_prefix_needs_sync(prefix: &Path, bundle: &RuntimeBundlePaths) -> bool {
    let installed_agent = prefix.join(agent_binary_filename());
    let installed_launcher = expected_launcher_path(prefix);
    let installed_panorama = prefix.join("panorama").join("dist").join("files");
    if !installed_agent.is_file() || !installed_launcher.is_file() || !installed_panorama.is_dir() {
        return true;
    }

    let meta_path = prefix.join("glamour-bundle.json");
    let installed_version = std::fs::read_to_string(&meta_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<InstalledBundleMeta>(&raw).ok())
        .map(|m| m.version);
    if installed_version.as_deref() != Some(APP_VERSION) {
        return true;
    }

    if !files_identical(&bundle.agent_bin, &installed_agent) {
        return true;
    }

    if !dirs_identical(&bundle.panorama_files_dir, &installed_panorama) {
        return true;
    }

    #[cfg(target_os = "windows")]
    if windows_launcher_scripts_need_sync(prefix, &bundle.launcher_dir) {
        return true;
    }
    #[cfg(not(target_os = "windows"))]
    if linux_launcher_scripts_need_sync(prefix, &bundle.launcher_dir) {
        return true;
    }

    let installed_manifest = prefix.join("panorama").join("dist").join("manifest.json");
    match &bundle.panorama_manifest {
        Some(src) if src.is_file() => !files_identical(src, &installed_manifest),
        _ => installed_manifest.exists(),
    }
}

fn normalize_ps1_template(raw: &str) -> String {
    const STAMPED_VARS: &[&str] = &[
        "$InstalledAgentBin",
        "$InstalledDesktopBin",
        "$InstalledPanoramaDir",
        "$InstalledCitadelDir",
        "$InstalledConfigDir",
        "$InstalledServerUrl",
        "$InstalledBridgeUrl",
    ];
    let stripped = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
    let mut out = String::with_capacity(stripped.len());
    for line in stripped.lines() {
        let clean_line = line.trim_end_matches('\r');
        // Normalize ONLY quoted string-literal assignments (`$Installed* = "..."` or `'...'`),
        // NOT runtime logic lines like `$InstalledAgentBin = Remove-WinVerbatimPrefix $InstalledAgentBin`.
        if let Some(var) = STAMPED_VARS.iter().find(|v| {
            clean_line
                .strip_prefix(&format!("{v} = "))
                .is_some_and(|rhs| rhs.starts_with('"') || rhs.starts_with('\''))
        }) {
            out.push_str(var);
            out.push_str(" = \"\"");
        } else {
            out.push_str(clean_line);
        }
        out.push('\n');
    }
    out
}

fn normalize_sh_template(raw: &str) -> String {
    const STAMPED_VARS: &[&str] = &[
        "INSTALLED_AGENT_BIN",
        "INSTALLED_DESKTOP_BIN",
        "INSTALLED_PANORAMA_DIR",
        "INSTALLED_CITADEL_DIR",
        "INSTALLED_CONFIG_DIR",
        "INSTALLED_SERVER_URL",
        "INSTALLED_BRIDGE_URL",
    ];
    let mut out = String::with_capacity(raw.len());
    for line in raw.lines() {
        let clean_line = line.trim_end_matches('\r');
        if let Some(var) = STAMPED_VARS.iter().find(|v| {
            clean_line
                .strip_prefix(&format!("{v}="))
                .is_some_and(|rhs| rhs.starts_with('"') || rhs.starts_with('\''))
        }) {
            out.push_str(var);
            out.push_str("=\"\"");
        } else {
            out.push_str(clean_line);
        }
        out.push('\n');
    }
    out
}

/// Returns `true` when installed Windows launcher scripts (`glamour-launch.cmd` or
/// `glamour-launch.ps1`) are missing or differ in logic from `launcher_dir` (ignoring stamped
/// per-machine `$Installed*` assignments and UTF-8 BOM / CRLF differences).
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) fn windows_launcher_scripts_need_sync(prefix: &Path, launcher_dir: &Path) -> bool {
    let cmd_src = launcher_dir.join("glamour-launch.cmd");
    let cmd_dst = prefix.join("glamour-launch.cmd");
    if !cmd_dst.is_file() || (cmd_src.is_file() && !files_identical(&cmd_src, &cmd_dst)) {
        return true;
    }

    let ps1_src = launcher_dir.join("glamour-launch.ps1");
    let ps1_dst = prefix.join("glamour-launch.ps1");
    if !ps1_dst.is_file() {
        return true;
    }
    if ps1_src.is_file() {
        let (Ok(raw_src), Ok(raw_dst)) = (
            std::fs::read_to_string(&ps1_src),
            std::fs::read_to_string(&ps1_dst),
        ) else {
            return true;
        };
        if normalize_ps1_template(&raw_src) != normalize_ps1_template(&raw_dst) {
            return true;
        }
    }
    false
}

/// Returns `true` when installed `glamour-launch.sh` is missing or differs in logic from
/// `launcher_dir` (ignoring stamped per-machine `INSTALLED_*` assignments).
#[cfg_attr(target_os = "windows", allow(dead_code))]
pub(crate) fn linux_launcher_scripts_need_sync(prefix: &Path, launcher_dir: &Path) -> bool {
    let sh_src = launcher_dir.join("glamour-launch.sh");
    let sh_dst = prefix.join("glamour-launch.sh");
    if !sh_dst.is_file() {
        return true;
    }
    if sh_src.is_file() {
        let (Ok(raw_src), Ok(raw_dst)) = (
            std::fs::read_to_string(&sh_src),
            std::fs::read_to_string(&sh_dst),
        ) else {
            return true;
        };
        if normalize_sh_template(&raw_src) != normalize_sh_template(&raw_dst) {
            return true;
        }
    }
    false
}

/// Silently refreshes an *already-installed* runtime prefix when the bundled `glamour-agent`,
/// launcher scripts, or Panorama UI assets differ from what is installed (e.g. after upgrading the
/// desktop app or rebuilding Panorama assets). Does nothing if Glamour has not been installed into
/// `prefix` yet (and Steam has no Glamour launch options configured).
pub fn sync_installed_runtime_if_needed(
    resource_dir: Option<&Path>,
    prefix_override: Option<&Path>,
    config_dir_override: Option<&Path>,
) -> Result<Option<SyncPrefixResult>> {
    let prefix = prefix_override
        .map(Path::to_path_buf)
        .unwrap_or_else(canonical_runtime_prefix);
    let expected_launcher = expected_launcher_path(&prefix);
    let installed_in_prefix =
        expected_launcher.is_file() || prefix.join("glamour-bundle.json").is_file();
    let steam_root = discover_steam_root();
    let configured_in_steam = !installed_in_prefix
        && steam_root.as_deref().is_some_and(|root| {
            discover_steam_accounts_for_launcher(root, &expected_launcher)
                .iter()
                .any(|a| {
                    a.glamour_configured
                        && launcher_matches_expected(&a.current_launch_options, &expected_launcher)
                })
        });
    if !installed_in_prefix && !configured_in_steam {
        return Ok(None);
    }

    let bundle = discover_bundled_resources(resource_dir)?;
    if !runtime_prefix_needs_sync(&prefix, &bundle) {
        return Ok(None);
    }

    let config_dir = config_dir_override
        .map(Path::to_path_buf)
        .unwrap_or_else(default_config_dir);
    let citadel_dir = resolve_existing_citadel_dir(None, steam_root.as_deref());

    // Never stamp settings.json's `server_url` into INSTALLED_SERVER_URL / $InstalledServerUrl:
    // glamour-agent reads `settings.json` dynamically from `--config-dir`, whereas stamping it
    // turns a user setting into a permanent CLI `--server-url` override that blocks future edits.
    let synced = sync_runtime_prefix(
        &bundle,
        &prefix,
        citadel_dir.as_deref(),
        &config_dir,
        None,
        None,
    )?;
    Ok(Some(synced))
}

fn files_identical(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        return false;
    };
    if !ma.is_file() || !mb.is_file() || ma.len() != mb.len() {
        return false;
    }
    if normalize_cmp_path(&canonicalize_clean(a)) == normalize_cmp_path(&canonicalize_clean(b)) {
        return true;
    }
    let (Ok(ba), Ok(bb)) = (std::fs::read(a), std::fs::read(b)) else {
        return false;
    };
    ba == bb
}

fn collect_relative_files(root: &Path, cur: &Path, out: &mut BTreeMap<PathBuf, PathBuf>) -> bool {
    let Ok(rd) = std::fs::read_dir(cur) else {
        return false;
    };
    for entry in rd {
        let Ok(entry) = entry else {
            return false;
        };
        let Ok(ft) = entry.file_type() else {
            return false;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            if !collect_relative_files(root, &path, out) {
                return false;
            }
        } else if ft.is_file() {
            let Ok(rel) = path.strip_prefix(root) else {
                return false;
            };
            out.insert(rel.to_path_buf(), path);
        }
    }
    true
}

fn dirs_identical(a: &Path, b: &Path) -> bool {
    if !a.is_dir() || !b.is_dir() {
        return false;
    }
    if normalize_cmp_path(&canonicalize_clean(a)) == normalize_cmp_path(&canonicalize_clean(b)) {
        return true;
    }
    let mut map_a = BTreeMap::new();
    let mut map_b = BTreeMap::new();
    if !collect_relative_files(a, a, &mut map_a) || !collect_relative_files(b, b, &mut map_b) {
        return false;
    }
    if map_a.len() != map_b.len() {
        return false;
    }
    map_a.iter().all(|(rel, pa)| {
        map_b
            .get(rel)
            .is_some_and(|pb| files_identical(pa, pb))
    })
}

fn sh_single_quote(val: &str) -> String {
    let escaped = val.replace('\'', "'\"'\"'");
    format!("'{escaped}'")
}

/// Stamps `INSTALLED_*` config lines into `launcher/glamour-launch.sh` matching `scripts/install.sh`.
pub fn stamp_linux_launcher_script(
    template: &str,
    agent_bin: &Path,
    panorama_dir: &Path,
    citadel_dir: Option<&Path>,
    config_dir: Option<&Path>,
    server_url: Option<&str>,
    bridge_url: Option<&str>,
) -> String {
    let citadel = citadel_dir.map(|p| p.to_string_lossy().into_owned());
    let config = config_dir.map(|p| p.to_string_lossy().into_owned());
    let server = server_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let bridge = bridge_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let mut out = String::with_capacity(template.len() + 256);
    for line in template.lines() {
        let replaced = match line {
            "INSTALLED_AGENT_BIN=\"\"" => format!(
                "INSTALLED_AGENT_BIN={}",
                sh_single_quote(&agent_bin.to_string_lossy())
            ),
            "INSTALLED_PANORAMA_DIR=\"\"" => format!(
                "INSTALLED_PANORAMA_DIR={}",
                sh_single_quote(&panorama_dir.to_string_lossy())
            ),
            "INSTALLED_CITADEL_DIR=\"\"" if citadel.is_some() => format!(
                "INSTALLED_CITADEL_DIR={}",
                sh_single_quote(citadel.as_deref().unwrap())
            ),
            "INSTALLED_CONFIG_DIR=\"\"" if config.is_some() => format!(
                "INSTALLED_CONFIG_DIR={}",
                sh_single_quote(config.as_deref().unwrap())
            ),
            "INSTALLED_SERVER_URL=\"\"" if server.is_some() => format!(
                "INSTALLED_SERVER_URL={}",
                sh_single_quote(server.as_deref().unwrap())
            ),
            "INSTALLED_BRIDGE_URL=\"\"" if bridge.is_some() => format!(
                "INSTALLED_BRIDGE_URL={}",
                sh_single_quote(bridge.as_deref().unwrap())
            ),
            other => other.to_string(),
        };
        out.push_str(&replaced);
        out.push('\n');
    }
    out
}

fn ps_single_quote(val: &str) -> String {
    let mut escaped = String::with_capacity(val.len() + 2);
    escaped.push('\'');
    for ch in val.chars() {
        // PowerShell 5.1 treats ASCII `'` and Unicode curly single quotes as string delimiters.
        if matches!(ch, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            escaped.push(ch);
            escaped.push(ch);
        } else {
            escaped.push(ch);
        }
    }
    escaped.push('\'');
    escaped
}

/// Stamps `$Installed*` config assignments into `launcher/glamour-launch.ps1` matching `scripts/install.ps1`.
pub fn stamp_windows_launcher_ps1(
    template: &str,
    agent_bin: &Path,
    panorama_dir: &Path,
    citadel_dir: Option<&Path>,
    config_dir: Option<&Path>,
    server_url: Option<&str>,
    bridge_url: Option<&str>,
) -> String {
    let agent_clean = strip_windows_verbatim_prefix(agent_bin);
    let panorama_clean = strip_windows_verbatim_prefix(panorama_dir);
    let citadel_clean = citadel_dir.map(strip_windows_verbatim_prefix);
    let config_clean = config_dir.map(strip_windows_verbatim_prefix);

    let mut content = template.to_string();
    content = content.replace(
        "$InstalledAgentBin = \"\"",
        &format!(
            "$InstalledAgentBin = {}",
            ps_single_quote(&agent_clean.to_string_lossy())
        ),
    );
    content = content.replace(
        "$InstalledPanoramaDir = \"\"",
        &format!(
            "$InstalledPanoramaDir = {}",
            ps_single_quote(&panorama_clean.to_string_lossy())
        ),
    );
    if let Some(citadel) = citadel_clean.as_deref() {
        content = content.replace(
            "$InstalledCitadelDir = \"\"",
            &format!(
                "$InstalledCitadelDir = {}",
                ps_single_quote(&citadel.to_string_lossy())
            ),
        );
    }
    if let Some(cfg) = config_clean.as_deref() {
        content = content.replace(
            "$InstalledConfigDir = \"\"",
            &format!(
                "$InstalledConfigDir = {}",
                ps_single_quote(&cfg.to_string_lossy())
            ),
        );
    }
    if let Some(srv) = server_url.map(str::trim).filter(|s| !s.is_empty()) {
        content = content.replace(
            "$InstalledServerUrl = \"\"",
            &format!("$InstalledServerUrl = {}", ps_single_quote(srv)),
        );
    }
    if let Some(br) = bridge_url.map(str::trim).filter(|s| !s.is_empty()) {
        content = content.replace(
            "$InstalledBridgeUrl = \"\"",
            &format!("$InstalledBridgeUrl = {}", ps_single_quote(br)),
        );
    }
    content
}

/// One-click runtime sync + Steam Launch Options setup with safe Steam-running guard.
pub fn setup_steam_one_click(req: SetupRequest) -> Result<SetupResult> {
    let bundle = discover_bundled_resources(req.resource_dir.as_deref())?;
    let prefix = req.prefix.unwrap_or_else(canonical_runtime_prefix);
    let config_dir = req.config_dir.unwrap_or_else(default_config_dir);
    let steam_root = req.steam_root.or_else(discover_steam_root);
    let citadel_dir = resolve_existing_citadel_dir(req.citadel_dir.as_deref(), steam_root.as_deref());

    let sync = sync_runtime_prefix(
        &bundle,
        &prefix,
        citadel_dir.as_deref(),
        &config_dir,
        req.server_url.as_deref(),
        req.bridge_url.as_deref(),
    )?;

    let manual_launch_options =
        compose_launch_options("", &sync.launcher_path, cfg!(target_os = "windows"));

    let accounts = steam_root
        .as_deref()
        .map(|root| discover_steam_accounts_for_launcher(root, &sync.launcher_path))
        .unwrap_or_default();

    let target_accounts = filter_accounts(&accounts, &req.account_ids);
    if target_accounts.is_empty() {
        return Ok(SetupResult {
            status: SetupStatus::NoSteamAccounts,
            sync,
            steam_restarted: false,
            patched_accounts: Vec::new(),
            accounts,
            manual_launch_options,
            message: "Runtime synced, but no Steam accounts were found. Paste the Launch Options manually in Steam.".into(),
        });
    }

    let any_needs_patch = target_accounts.iter().any(|acct| {
        let next = compose_launch_options(
            &acct.current_launch_options,
            &sync.launcher_path,
            cfg!(target_os = "windows"),
        );
        next != acct.current_launch_options
    });

    if !any_needs_patch {
        return Ok(SetupResult {
            status: SetupStatus::Configured,
            sync,
            steam_restarted: false,
            patched_accounts: Vec::new(),
            accounts,
            manual_launch_options,
            message: "Glamour runtime synced and Steam Launch Options were already up to date."
                .into(),
        });
    }

    let steam_was_running = is_steam_running();
    if steam_was_running && !req.auto_restart_steam {
        return Ok(SetupResult {
            status: SetupStatus::SteamRunning,
            sync,
            steam_restarted: false,
            patched_accounts: Vec::new(),
            accounts,
            manual_launch_options,
            message: "Steam is currently running. Quit Steam to apply Launch Options automatically, or copy them manually.".into(),
        });
    }

    if steam_was_running {
        request_steam_shutdown()?;
    }

    // Re-read accounts AFTER Steam shutdown so we patch the flushed localconfig.vdf on disk,
    // and guarantee Steam relaunches even if patching encounters an error.
    let patch_res = (|| -> Result<Vec<PatchLocalConfigResult>> {
        let fresh_accounts = steam_root
            .as_deref()
            .map(|root| discover_steam_accounts_for_launcher(root, &sync.launcher_path))
            .unwrap_or_else(|| accounts.clone());
        let fresh_targets = filter_accounts(&fresh_accounts, &req.account_ids);
        let mut out = Vec::with_capacity(fresh_targets.len());
        for acct in &fresh_targets {
            let next_opts = compose_launch_options(
                &acct.current_launch_options,
                &sync.launcher_path,
                cfg!(target_os = "windows"),
            );
            let res = patch_localconfig_file(
                &acct.account_id,
                &acct.localconfig_path,
                DEADLOCK_APP_ID,
                &next_opts,
            )?;
            out.push(res);
        }
        Ok(out)
    })();

    let mut steam_restarted = false;
    if steam_was_running && req.relaunch_steam_after_patch && launch_steam().is_ok() {
        steam_restarted = true;
    }

    let patched_accounts = patch_res?;

    let updated_accounts = steam_root
        .as_deref()
        .map(|root| discover_steam_accounts_for_launcher(root, &sync.launcher_path))
        .unwrap_or(accounts);

    let changed_count = patched_accounts.iter().filter(|p| p.changed).count();
    let message = if changed_count == 0 {
        "Glamour runtime synced and Steam Launch Options were already up to date.".into()
    } else {
        format!(
            "Glamour configured for {} Steam account(s){}.",
            changed_count,
            if steam_restarted {
                " and Steam was restarted"
            } else {
                ""
            }
        )
    };

    Ok(SetupResult {
        status: SetupStatus::Configured,
        sync,
        steam_restarted,
        patched_accounts,
        accounts: updated_accounts,
        manual_launch_options,
        message,
    })
}

/// One-click safe Steam uninstall: strips Glamour (and legacy SyncLock) from Steam Launch Options, cleans
/// `gameinfo.gi`, optionally removes runtime prefix, and preserves `<config_dir>/library/`
/// and `settings.json` unless `purge_user_data == true`.
pub fn uninstall_one_click(req: UninstallRequest) -> Result<UninstallResult> {
    let prefix = req.prefix.unwrap_or_else(canonical_runtime_prefix);
    let config_dir = req.config_dir.unwrap_or_else(default_config_dir);
    let cache_dir = req.cache_dir.unwrap_or_else(default_cache_dir);
    let steam_root = req.steam_root.or_else(discover_steam_root);
    let citadel_dir = resolve_existing_citadel_dir(req.citadel_dir.as_deref(), steam_root.as_deref());

    let expected_launcher = expected_launcher_path(&prefix);
    let accounts = steam_root
        .as_deref()
        .map(|root| discover_steam_accounts_for_launcher(root, &expected_launcher))
        .unwrap_or_default();
    let target_accounts = filter_accounts(&accounts, &req.account_ids);
    let accounts_needing_patch: Vec<&SteamAccount> = target_accounts
        .iter()
        .filter(|a| strip_launch_options(&a.current_launch_options) != a.current_launch_options.trim())
        .collect();

    let steam_was_running = !accounts_needing_patch.is_empty() && is_steam_running();
    if steam_was_running && !req.auto_restart_steam {
        return Ok(UninstallResult {
            status: UninstallStatus::SteamRunning,
            steam_restarted: false,
            patched_accounts: Vec::new(),
            gameinfo_cleaned: false,
            prefix_removed: false,
            user_data_purged: false,
            removed_paths: Vec::new(),
            accounts,
            message: "Steam is currently running. Quit Steam to remove Launch Options cleanly before uninstalling.".into(),
        });
    }

    if steam_was_running {
        request_steam_shutdown()?;
    }

    // Re-read accounts AFTER Steam shutdown and always relaunch Steam on error if we shut it down.
    let patch_res = (|| -> Result<Vec<PatchLocalConfigResult>> {
        let fresh_accounts = steam_root
            .as_deref()
            .map(|root| discover_steam_accounts_for_launcher(root, &expected_launcher))
            .unwrap_or_else(|| accounts.clone());
        let fresh_targets = filter_accounts(&fresh_accounts, &req.account_ids);
        let mut out = Vec::new();
        for acct in &fresh_targets {
            let stripped = strip_launch_options(&acct.current_launch_options);
            if stripped == acct.current_launch_options.trim() {
                continue;
            }
            let res = patch_localconfig_file(
                &acct.account_id,
                &acct.localconfig_path,
                DEADLOCK_APP_ID,
                &stripped,
            )?;
            out.push(res);
        }
        Ok(out)
    })();

    let mut steam_restarted = false;
    if steam_was_running && req.relaunch_steam_after_patch && launch_steam().is_ok() {
        steam_restarted = true;
    }

    let patched_accounts = patch_res?;

    let (gameinfo_cleaned, prefix_removed, mut removed_paths) =
        cleanup_non_steam_uninstall_artifacts(&prefix, citadel_dir.as_deref(), req.remove_runtime_prefix)?;

    let mut user_data_purged = false;
    if req.purge_user_data {
        let state_dir = runtime_state_dir();
        for dir in [&config_dir, &cache_dir, &state_dir] {
            if !dir.is_dir() || !is_safe_removable_dir(dir) {
                continue;
            }
            if dir_contains_desktop_app_files(dir) {
                if remove_state_files_only(dir, &mut removed_paths) {
                    user_data_purged = true;
                }
            } else if std::fs::remove_dir_all(dir).is_ok() {
                removed_paths.push(dir.clone());
                user_data_purged = true;
            }
        }
    }

    let updated_accounts = steam_root
        .as_deref()
        .map(|root| discover_steam_accounts_for_launcher(root, &expected_launcher))
        .unwrap_or(accounts);

    let message = if req.purge_user_data {
        "Glamour uninstalled from Steam and local user data purged.".into()
    } else {
        "Glamour removed from Steam and gameinfo.gi cleaned. Your solo mod library and settings were preserved.".into()
    };

    Ok(UninstallResult {
        status: UninstallStatus::Uninstalled,
        steam_restarted,
        patched_accounts,
        gameinfo_cleaned,
        prefix_removed,
        user_data_purged,
        removed_paths,
        accounts: updated_accounts,
        message,
    })
}

fn filter_accounts(accounts: &[SteamAccount], account_ids: &[String]) -> Vec<SteamAccount> {
    if account_ids.is_empty() {
        return accounts.to_vec();
    }
    let set: HashSet<&str> = account_ids.iter().map(String::as_str).collect();
    accounts
        .iter()
        .filter(|a| set.contains(a.account_id.as_str()))
        .cloned()
        .collect()
}

fn cleanup_virtual_mountpoint(citadel_dir: &Path) {
    #[cfg(target_os = "linux")]
    {
        let proc_mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
        let canon_parent = std::fs::canonicalize(citadel_dir).ok();
        for subdir in ["glamour", "synclock"] {
            let mountpoint = citadel_dir.join(subdir);
            let enotconn = std::fs::metadata(&mountpoint)
                .err()
                .and_then(|e| e.raw_os_error())
                == Some(107);
            let mp_str = mountpoint.to_string_lossy();
            let mp_canon = canon_parent
                .as_ref()
                .map(|p| p.join(subdir).to_string_lossy().into_owned());
            let mounted = enotconn
                || proc_mounts.lines().any(|line| {
                    line.split_whitespace().nth(1).is_some_and(|raw| {
                        let unescaped = glamour_agent::doctor::unescape_proc_mount_path(raw);
                        unescaped == mp_str || mp_canon.as_deref() == Some(unescaped.as_str())
                    })
                });
            if mounted {
                for bin in ["fusermount3", "fusermount"] {
                    if let Ok(status) = std::process::Command::new(bin)
                        .args(["-uz"])
                        .arg(&mountpoint)
                        .status()
                        && status.success()
                    {
                        break;
                    }
                }
            }
            if mountpoint.is_dir() {
                let _ = std::fs::remove_dir(&mountpoint);
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = glamour_vfs::windows_mount::cleanup_glamour_mountpoint(citadel_dir);
    }
}

/// Cleans non-Steam-dependent uninstall artifacts (`gameinfo.gi`, virtual mountpoint, and
/// runtime-owned files under `prefix`) even when Steam is currently running (e.g. during a
/// headless Windows NSIS `PREUNINSTALL` hook).
pub fn cleanup_non_steam_uninstall_artifacts(
    prefix: &Path,
    citadel_dir: Option<&Path>,
    remove_runtime_prefix: bool,
) -> Result<(bool, bool, Vec<PathBuf>)> {
    let resolved_citadel = match citadel_dir {
        Some(c) => Some(c.to_path_buf()),
        None => {
            let steam_root = discover_steam_root();
            resolve_existing_citadel_dir(None, steam_root.as_deref())
        }
    };
    let mut gameinfo_cleaned = false;
    if let Some(citadel) = resolved_citadel.as_deref() {
        if citadel.join("gameinfo.gi").is_file()
            && let Ok(removed) = glamour_vfs::gameinfo::remove_glamour_search_path(citadel)
        {
            gameinfo_cleaned = removed;
        }
        cleanup_virtual_mountpoint(citadel);
    }

    let mut removed_paths: Vec<PathBuf> = Vec::new();
    let mut prefix_removed = false;
    if remove_runtime_prefix && prefix.is_dir() && is_safe_removable_dir(prefix) {
        if dir_contains_desktop_app_files(prefix) {
            // Shared Windows NSIS `$INSTDIR` (`%LOCALAPPDATA%\Glamour`) holds Glamour.exe and
            // uninstall.exe: remove ONLY runtime-owned artifacts without destroying the app itself.
            if remove_runtime_owned_artifacts(prefix, &mut removed_paths)? {
                prefix_removed = true;
            }
        } else {
            std::fs::remove_dir_all(prefix)?;
            removed_paths.push(prefix.to_path_buf());
            prefix_removed = true;
        }
    }
    Ok((gameinfo_cleaned, prefix_removed, removed_paths))
}

fn dir_contains_desktop_app_files(dir: &Path) -> bool {
    const DESKTOP_FILES: &[&str] = &["Glamour.exe", "glamour.exe", "uninstall.exe", "Uninstall.exe"];
    if DESKTOP_FILES.iter().any(|name| dir.join(name).is_file()) {
        return true;
    }
    dir.join("runtime").is_dir() || dir.join("EBWebView").is_dir()
}

fn remove_runtime_owned_artifacts(prefix: &Path, removed_paths: &mut Vec<PathBuf>) -> Result<bool> {
    const OWNED_FILES: &[&str] = &[
        "glamour-agent",
        "glamour-agent.exe",
        "glamour-agent.exe.old",
        "glamour-launch.sh",
        "glamour-launch.cmd",
        "glamour-launch.ps1",
        "glamour-bundle.json",
        DESKTOP_APP_PATH_FILE,
    ];
    let mut removed_any = false;
    for name in OWNED_FILES {
        let p = prefix.join(name);
        if (p.is_file() || std::fs::symlink_metadata(&p).is_ok())
            && std::fs::remove_file(&p).is_ok()
        {
            removed_paths.push(p);
            removed_any = true;
        }
    }
    let panorama_dir = prefix.join("panorama");
    if panorama_dir.is_dir() {
        std::fs::remove_dir_all(&panorama_dir)?;
        removed_paths.push(panorama_dir);
        removed_any = true;
    }
    // Remove prefix directory itself only if completely empty now.
    let _ = std::fs::remove_dir(prefix);
    Ok(removed_any)
}

fn remove_state_files_only(dir: &Path, removed_paths: &mut Vec<PathBuf>) -> bool {
    let mut removed_any = false;
    for name in ["runtime.json", "glamour-agent.log"] {
        let p = dir.join(name);
        if p.is_file() && std::fs::remove_file(&p).is_ok() {
            removed_paths.push(p);
            removed_any = true;
        }
    }
    removed_any
}

pub(crate) fn is_safe_removable_dir(dir: &Path) -> bool {
    if dir.as_os_str().is_empty() || dir.parent().is_none() {
        return false;
    }
    let norm = canonicalize_clean(dir);
    if norm.parent().is_none() {
        return false;
    }
    let norm_cmp = normalize_cmp_path(&norm).trim_end_matches('/').to_string();
    if norm_cmp.is_empty() {
        return false;
    }
    // Reject top-level OS / system / user root directories.
    const PROTECTED_SYSTEM_DIRS: &[&str] = &[
        "/",
        "/bin",
        "/boot",
        "/dev",
        "/etc",
        "/home",
        "/lib",
        "/lib64",
        "/opt",
        "/proc",
        "/root",
        "/run",
        "/sbin",
        "/srv",
        "/sys",
        "/tmp",
        "/usr",
        "/var",
        "c:",
        "c:/windows",
        "c:/users",
        "c:/program files",
        "c:/program files (x86)",
        "c:/programdata",
    ];
    let lower_cmp = norm_cmp.to_ascii_lowercase();
    if PROTECTED_SYSTEM_DIRS.contains(&lower_cmp.as_str()) {
        return false;
    }
    // Reject exact matches OR ancestors of user home / XDG / AppData base directories.
    for env_key in [
        "HOME",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "XDG_DATA_HOME",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_STATE_HOME",
    ] {
        if let Ok(val) = std::env::var(env_key)
            && !val.trim().is_empty()
        {
            let p_norm = canonicalize_clean(Path::new(val.trim()));
            let p_cmp = normalize_cmp_path(&p_norm).trim_end_matches('/').to_string();
            if p_cmp.is_empty() {
                continue;
            }
            if norm_cmp == p_cmp
                || p_cmp.starts_with(&format!("{norm_cmp}/"))
            {
                return false;
            }
        }
    }
    true
}

fn copy_agent_binary_safe(src: &Path, dst: &Path) -> Result<bool> {
    let bytes = std::fs::read(src)?;
    if dst.is_file()
        && let Ok(existing) = std::fs::read(dst)
        && existing == bytes
    {
        return Ok(false);
    }
    match write_bytes_atomic(dst, &bytes, true) {
        Ok(()) => Ok(true),
        #[cfg(target_os = "windows")]
        Err(Error::Io(e))
            if e.kind() == std::io::ErrorKind::PermissionDenied
                || matches!(e.raw_os_error(), Some(5 | 32)) =>
        {
            // On Windows, a running executable cannot be overwritten directly, but NTFS permits
            // renaming it aside to `.old` before moving the updated binary into place.
            let old_path = dst.with_file_name(format!("{}.old", agent_binary_filename()));
            let _ = std::fs::remove_file(&old_path);
            std::fs::rename(dst, &old_path)?;
            write_bytes_atomic(dst, &bytes, true)?;
            Ok(true)
        }
        Err(e) => Err(e),
    }
}

fn sync_dir_atomic(src: &Path, dst: &Path) -> Result<usize> {
    let parent = dst.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let fname = dst
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("files");
    let seq = SYNC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let stage = parent.join(format!(".{fname}.glamour-tmp.{pid}.{seq}"));
    let backup = parent.join(format!(".{fname}.glamour-old.{pid}.{seq}"));

    if stage.exists() {
        let _ = std::fs::remove_dir_all(&stage);
    }
    let copied = match copy_dir_recursive(src, &stage) {
        Ok(n) => n,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&stage);
            return Err(e);
        }
    };

    let had_dst = dst.exists();
    if had_dst {
        if backup.exists() {
            let _ = std::fs::remove_dir_all(&backup);
        }
        if let Err(e) = std::fs::rename(dst, &backup) {
            let _ = std::fs::remove_dir_all(&stage);
            return Err(e.into());
        }
    }
    if let Err(e) = std::fs::rename(&stage, dst) {
        if had_dst {
            let _ = std::fs::rename(&backup, dst);
        }
        let _ = std::fs::remove_dir_all(&stage);
        return Err(e.into());
    }
    if had_dst {
        let _ = std::fs::remove_dir_all(&backup);
    }
    Ok(copied)
}

fn copy_file_atomic(src: &Path, dst: &Path, executable: bool) -> Result<()> {
    let bytes = std::fs::read(src)?;
    write_bytes_atomic(dst, &bytes, executable)
}

fn write_bytes_atomic(dst: &Path, bytes: &[u8], executable: bool) -> Result<()> {
    if let Some(parent) = dst.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let parent = dst.parent().unwrap_or_else(|| Path::new("."));
    let fname = dst
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let seq = SYNC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{fname}.glamour-tmp.{}.{seq}", std::process::id()));

    let write_res = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        #[cfg(unix)]
        if executable {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o755))?;
        }
        #[cfg(not(unix))]
        let _ = executable;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    if let Err(e) = std::fs::rename(&tmp, dst) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<usize> {
    let mut count = 0usize;
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if ft.is_dir() {
            count += copy_dir_recursive(&from, &to)?;
        } else if ft.is_file() {
            std::fs::copy(&from, &to)?;
            count += 1;
        }
    }
    Ok(count)
}

#[cfg(test)]
mod launcher_diff_tests {
    use super::*;

    #[test]
    fn linux_package_layout_finds_the_runtime_next_to_the_binary() {
        let usr = std::env::temp_dir().join(format!("glamour_packaged_roots_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&usr);
        let runtime = usr.join("lib/Glamour/runtime");
        std::fs::create_dir_all(usr.join("bin")).unwrap();
        std::fs::create_dir_all(&runtime).unwrap();
        let agent = runtime.join(agent_binary_filename());
        std::fs::write(&agent, b"agent").unwrap();
        assert_eq!(find_agent_bin(&packaged_roots(&usr.join("bin"))), Some(agent));
        std::fs::remove_dir_all(&usr).unwrap();
    }

    #[test]
    fn windows_launcher_diff_ignores_stamped_paths_and_detects_cmd_or_ps1_body_changes() {
        let base = std::env::temp_dir().join(format!(
            "glamour_launcher_diff_win_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let bundle_dir = base.join("bundle");
        let prefix = base.join("prefix");
        std::fs::create_dir_all(&bundle_dir).unwrap();
        std::fs::create_dir_all(&prefix).unwrap();

        let cmd_v1 = "@echo off\r\npowershell -File \"%~dp0glamour-launch.ps1\" %*\r\n";
        let ps1_v1 = "\
$InstalledAgentBin = \"\"
$InstalledPanoramaDir = \"\"
$InstalledCitadelDir = \"\"
Write-Host \"v1\"
";
        std::fs::write(bundle_dir.join("glamour-launch.cmd"), cmd_v1).unwrap();
        std::fs::write(bundle_dir.join("glamour-launch.ps1"), ps1_v1).unwrap();

        // Missing installed scripts -> needs sync.
        assert!(windows_launcher_scripts_need_sync(&prefix, &bundle_dir));

        // Stamp realistic Windows paths + UTF-8 BOM -> matches template, no sync needed!
        std::fs::write(prefix.join("glamour-launch.cmd"), cmd_v1).unwrap();
        let stamped = stamp_windows_launcher_ps1(
            ps1_v1,
            Path::new(r"C:\Users\Player\AppData\Local\Glamour\glamour-agent.exe"),
            Path::new(r"C:\Users\Player\AppData\Local\Glamour\panorama\dist\files"),
            Some(Path::new(r"C:\Games\Deadlock\game\citadel")),
            None,
            None,
            None,
        );
        let mut with_bom = vec![0xEF, 0xBB, 0xBF];
        with_bom.extend_from_slice(stamped.replace('\n', "\r\n").as_bytes());
        std::fs::write(prefix.join("glamour-launch.ps1"), with_bom).unwrap();
        assert!(!windows_launcher_scripts_need_sync(&prefix, &bundle_dir));

        // Update bundled glamour-launch.ps1 body -> detected!
        std::fs::write(
            bundle_dir.join("glamour-launch.ps1"),
            ps1_v1.replace("Write-Host \"v1\"", "Write-Host \"v2\""),
        )
        .unwrap();
        assert!(windows_launcher_scripts_need_sync(&prefix, &bundle_dir));

        // Restore ps1, update glamour-launch.cmd -> detected!
        std::fs::write(bundle_dir.join("glamour-launch.ps1"), ps1_v1).unwrap();
        assert!(!windows_launcher_scripts_need_sync(&prefix, &bundle_dir));
        std::fs::write(
            bundle_dir.join("glamour-launch.cmd"),
            "@echo off\r\nrem v2\r\n",
        )
        .unwrap();
        assert!(windows_launcher_scripts_need_sync(&prefix, &bundle_dir));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn linux_launcher_diff_ignores_stamped_paths_and_detects_script_changes() {
        let base = std::env::temp_dir().join(format!(
            "glamour_launcher_diff_lin_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let bundle_dir = base.join("bundle");
        let prefix = base.join("prefix");
        std::fs::create_dir_all(&bundle_dir).unwrap();
        std::fs::create_dir_all(&prefix).unwrap();

        let sh_v1 = "\
#!/usr/bin/env bash
INSTALLED_AGENT_BIN=\"\"
INSTALLED_PANORAMA_DIR=\"\"
INSTALLED_CITADEL_DIR=\"\"
exec \"$@\"
";
        std::fs::write(bundle_dir.join("glamour-launch.sh"), sh_v1).unwrap();
        let stamped = stamp_linux_launcher_script(
            sh_v1,
            Path::new("/home/u/.local/share/glamour/glamour-agent"),
            Path::new("/home/u/.local/share/glamour/panorama/dist/files"),
            Some(Path::new("/games/deadlock/game/citadel")),
            None,
            None,
            None,
        );
        std::fs::write(prefix.join("glamour-launch.sh"), stamped).unwrap();
        assert!(!linux_launcher_scripts_need_sync(&prefix, &bundle_dir));

        std::fs::write(
            bundle_dir.join("glamour-launch.sh"),
            sh_v1.replace("exec \"$@\"", "exec \"$@\" -condebug"),
        )
        .unwrap();
        assert!(linux_launcher_scripts_need_sync(&prefix, &bundle_dir));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn ps1_normalizer_detects_logic_changes_on_non_literal_installed_var_lines_and_handles_desktop_bin() {
        let repo_launcher = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../launcher");
        let real_ps1 = std::fs::read_to_string(repo_launcher.join("glamour-launch.ps1")).unwrap();
        let stamped = stamp_windows_launcher_ps1(
            &real_ps1,
            Path::new(r"C:\Users\Player\AppData\Local\Glamour\glamour-agent.exe"),
            Path::new(r"C:\Users\Player\AppData\Local\Glamour\panorama\dist\files"),
            Some(Path::new(r"C:\Games\Deadlock\game\citadel")),
            None,
            None,
            None,
        )
        .replace(
            "$InstalledDesktopBin = \"\"",
            "$InstalledDesktopBin = 'C:\\Users\\Player\\AppData\\Local\\Glamour\\Glamour.exe'",
        );
        assert_eq!(
            normalize_ps1_template(&real_ps1),
            normalize_ps1_template(&stamped),
            "stamped real glamour-launch.ps1 (including $InstalledDesktopBin) must normalize equal to template"
        );

        // Mutating runtime logic line `$InstalledAgentBin = Remove-WinVerbatimPrefix $InstalledAgentBin`
        // MUST NOT be swallowed as a stamped literal assignment!
        let mutated = real_ps1.replace(
            "$InstalledAgentBin = Remove-WinVerbatimPrefix $InstalledAgentBin",
            "$InstalledAgentBin = Remove-WinVerbatimPrefix ($InstalledAgentBin.Trim())",
        );
        assert_ne!(real_ps1, mutated);
        assert_ne!(
            normalize_ps1_template(&real_ps1),
            normalize_ps1_template(&mutated),
            "logic changes on `$InstalledAgentBin = Remove-WinVerbatimPrefix ...` must trigger launcher sync"
        );
    }
}
