//! `glamour-agent doctor` — offline-first environment and installation diagnostics.
//!
//! Read-only against Deadlock (`gameinfo.gi`, `pak01_dir.vpk`, `addons/`), never mounts
//! FUSE3/WinFsp, and skips network probes unless `--check-network` is explicitly passed.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{Read, Write as IoWrite};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use glamour_safety::validator::SafetyPolicy;
use glamour_vrf::hero_catalog::HeroCatalog;
use glamour_vrf::panorama_patch::{HOST_LAYOUT_PATH, patch_host_layout_scripts};
use glamour_vrf::sound_switch::{HeroSoundSlotPlan, build_convar_8track_soundstack};
use glamour_vrf::vpk::VpkArchive;

use crate::config::{GlamourSettings, default_cache_dir, default_config_dir};
use crate::identity::{short_prefix, to_hex, unix_now_secs};
use crate::library::LocalModLibrary;
use crate::{derive_panorama_bridge_url, load_panorama_files};

const STOCK_POPUP_ESC_MENU_PATH: &str = "panorama/layout/popups/popup_esc_menu.vxml_c";
const DEFAULT_HOST_LAYOUT_PATH: &str = "panorama/layout/hud_personal_best.vxml_c";
const NETWORK_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_DOCTOR_HTTP_BODY_BYTES: usize = 64 * 1024;
static DOCTOR_PROBE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DoctorStatus {
    Pass,
    Warn,
    Fail,
}

impl DoctorStatus {
    pub fn tag(self) -> &'static str {
        match self {
            Self::Pass => "[PASS]",
            Self::Warn => "[WARN]",
            Self::Fail => "[FAIL]",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorCheck {
    pub id: String,
    pub name: String,
    pub status: DoctorStatus,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub platform: String,
    pub generated_at_epoch_s: u64,
    pub checks: Vec<DoctorCheck>,
}

impl DoctorReport {
    pub fn exit_code(&self) -> i32 {
        if self.ok { 0 } else { 1 }
    }

    pub fn to_json_pretty(&self) -> std::result::Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    pub fn format_human(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "glamour-agent doctor ({})", self.platform);
        out.push('\n');

        let mut pass_count = 0usize;
        let mut warn_count = 0usize;
        let mut fail_count = 0usize;

        for check in &self.checks {
            match check.status {
                DoctorStatus::Pass => pass_count += 1,
                DoctorStatus::Warn => warn_count += 1,
                DoctorStatus::Fail => fail_count += 1,
            }
            let _ = writeln!(
                out,
                "{} {:<17} {}",
                check.status.tag(),
                check.id,
                check.name
            );
            let _ = writeln!(out, "       {}", check.summary);
            if let Some(detail) = &check.detail {
                let _ = writeln!(out, "       detail: {detail}");
            }
            if let Some(hint) = &check.hint {
                let _ = writeln!(out, "       hint:   {hint}");
            }
        }

        out.push('\n');
        let verdict = if self.ok { "OK" } else { "FAILED" };
        let warn_word = if warn_count == 1 { "warning" } else { "warnings" };
        let _ = writeln!(
            out,
            "Result: {verdict} ({pass_count} passed, {warn_count} {warn_word}, {fail_count} failed)"
        );
        out
    }
}

#[derive(Debug, Clone)]
pub struct DoctorOptions {
    pub citadel_dir: PathBuf,
    pub panorama_dir: Option<PathBuf>,
    pub config_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub bridge_url: Option<String>,
    pub server_url: Option<String>,
    pub check_network: bool,
}

impl Default for DoctorOptions {
    fn default() -> Self {
        Self {
            citadel_dir: default_citadel_dir(),
            panorama_dir: None,
            config_dir: default_config_dir(),
            cache_dir: default_cache_dir(),
            bridge_url: crate::config::env_var_with_legacy(
                "GLAMOUR_BRIDGE_URL",
                "SYNCLOCK_BRIDGE_URL",
            ),
            server_url: crate::config::env_var_with_legacy(
                "GLAMOUR_SERVER_URL",
                "SYNCLOCK_SERVER_URL",
            ),
            check_network: false,
        }
    }
}

/// Normalizes either a Deadlock root directory (`.../Deadlock`) or a `game/citadel`
/// directory to the `game/citadel` path.
pub fn normalize_citadel_dir(raw: PathBuf) -> PathBuf {
    let nested = raw.join("game").join("citadel");
    if nested.join("pak01_dir.vpk").is_file() {
        return nested;
    }
    raw
}

/// Parses Steam `libraryfolders.vdf` and returns candidate `steamapps/common/Deadlock/game/citadel` paths.
///
/// Tracks VDF block depth so numeric Steam app IDs inside `"apps" { "1422450" "..." }` blocks
/// are ignored, and requires legacy numeric keys to hold filesystem-like paths.
fn parse_steam_library_citadel_paths(vdf_path: &Path) -> Vec<PathBuf> {
    let Ok(raw) = std::fs::read_to_string(vdf_path) else {
        return Vec::new();
    };
    parse_steam_library_vdf_text(&raw)
}

fn parse_steam_library_vdf_text(raw: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut brace_depth: usize = 0;
    let mut pending_section_key: Option<String> = None;
    let mut apps_block_depth: Option<usize> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }
        if trimmed == "{" {
            brace_depth += 1;
            if apps_block_depth.is_none()
                && pending_section_key
                    .as_deref()
                    .is_some_and(|k| k.eq_ignore_ascii_case("apps"))
            {
                apps_block_depth = Some(brace_depth);
            }
            pending_section_key = None;
            continue;
        }
        if trimmed == "}" {
            if apps_block_depth == Some(brace_depth) {
                apps_block_depth = None;
            }
            brace_depth = brace_depth.saturating_sub(1);
            pending_section_key = None;
            continue;
        }

        let Some(rest) = trimmed.strip_prefix('"') else {
            continue;
        };
        let Some(k_end) = rest.find('"') else {
            continue;
        };
        let key = &rest[..k_end];
        let after_key = rest[k_end + 1..].trim_start();

        // Single-quoted key header (next line has `{`).
        if !after_key.starts_with('"') {
            if after_key.starts_with('{') {
                brace_depth += 1;
                if apps_block_depth.is_none() && key.eq_ignore_ascii_case("apps") {
                    apps_block_depth = Some(brace_depth);
                }
                pending_section_key = None;
            } else {
                pending_section_key = Some(key.to_string());
            }
            continue;
        }
        pending_section_key = None;

        // Ignore everything inside `"apps" { ... }` (contains numeric app IDs & byte sizes).
        if apps_block_depth.is_some() {
            continue;
        }

        let is_path_key = key.eq_ignore_ascii_case("path");
        let is_legacy_index_key = key.chars().all(|c| c.is_ascii_digit()) && brace_depth <= 1;
        if !is_path_key && !is_legacy_index_key {
            continue;
        }

        let Some(val_rest) = after_key.strip_prefix('"') else {
            continue;
        };
        let Some(v_end) = val_rest.find('"') else {
            continue;
        };
        let raw_val = val_rest[..v_end].replace("\\\\", "\\");
        let looks_like_path =
            raw_val.starts_with('/') || raw_val.contains(":\\") || raw_val.contains(":/");
        if raw_val.is_empty() || !looks_like_path {
            continue;
        }
        #[cfg(not(target_os = "windows"))]
        let lib_root = PathBuf::from(raw_val.replace('\\', "/"));
        #[cfg(target_os = "windows")]
        let lib_root = PathBuf::from(raw_val);
        out.push(
            lib_root
                .join("steamapps")
                .join("common")
                .join("Deadlock")
                .join("game")
                .join("citadel"),
        );
    }
    out
}

/// Discovers the default Deadlock `game/citadel` directory using `DEADLOCK_CITADEL_DIR`
/// first, then standard Steam installation locations and `libraryfolders.vdf`.
pub fn default_citadel_dir() -> PathBuf {
    if let Ok(env_dir) = std::env::var("DEADLOCK_CITADEL_DIR")
        && !env_dir.trim().is_empty()
    {
        return normalize_citadel_dir(PathBuf::from(env_dir));
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut vdf_files: Vec<PathBuf> = Vec::new();
    #[cfg(not(target_os = "windows"))]
    {
        if let Ok(home) = std::env::var("HOME") {
            let h = PathBuf::from(&home);
            candidates.push(h.join(".local/share/Steam/steamapps/common/Deadlock/game/citadel"));
            candidates.push(h.join(".steam/steam/steamapps/common/Deadlock/game/citadel"));
            candidates.push(h.join(".steam/root/steamapps/common/Deadlock/game/citadel"));
            candidates.push(
                h.join(".var/app/com.valvesoftware.Steam/.local/share/Steam/steamapps/common/Deadlock/game/citadel"),
            );
            vdf_files.push(h.join(".local/share/Steam/steamapps/libraryfolders.vdf"));
            vdf_files.push(h.join(".local/share/Steam/config/libraryfolders.vdf"));
            vdf_files.push(h.join(".steam/steam/steamapps/libraryfolders.vdf"));
            vdf_files.push(h.join(".steam/root/steamapps/libraryfolders.vdf"));
            vdf_files.push(
                h.join(".var/app/com.valvesoftware.Steam/.local/share/Steam/steamapps/libraryfolders.vdf"),
            );
        }
    }
    #[cfg(target_os = "windows")]
    {
        for root in [
            r"C:\Program Files (x86)\Steam",
            r"C:\Program Files\Steam",
        ] {
            let r = PathBuf::from(root);
            candidates.push(r.join(r"steamapps\common\Deadlock\game\citadel"));
            vdf_files.push(r.join(r"steamapps\libraryfolders.vdf"));
            vdf_files.push(r.join(r"config\libraryfolders.vdf"));
        }
        candidates.push(PathBuf::from(
            r"D:\SteamLibrary\steamapps\common\Deadlock\game\citadel",
        ));
        candidates.push(PathBuf::from(
            r"E:\SteamLibrary\steamapps\common\Deadlock\game\citadel",
        ));
    }

    for vdf in vdf_files {
        candidates.extend(parse_steam_library_citadel_paths(&vdf));
    }

    for candidate in &candidates {
        if candidate.join("pak01_dir.vpk").is_file() {
            return candidate.clone();
        }
    }

    candidates
        .into_iter()
        .next()
        .unwrap_or_else(|| PathBuf::from("game/citadel"))
}

/// Discovers the compiled `panorama/dist/files` directory if present nearby or in the install prefix.
pub fn discover_panorama_files_dir() -> Option<PathBuf> {
    discover_panorama_assets(None).files_dir
}

/// Resolves the compiled Panorama UI `files/` directory from an explicit `--panorama-dir`
/// (supporting either `panorama/dist/files` or `panorama/dist`), or auto-discovers it when `None`.
pub fn resolve_panorama_files_dir(explicit_dir: Option<&Path>) -> Option<PathBuf> {
    discover_panorama_assets(explicit_dir).files_dir
}

/// Runs the full Glamour diagnostic suite and returns a structured [`DoctorReport`].
pub async fn run_doctor(opts: &DoctorOptions) -> DoctorReport {
    let citadel_dir = normalize_citadel_dir(opts.citadel_dir.clone());
    let discovered_panorama = discover_panorama_assets(opts.panorama_dir.as_deref());

    let live_beacon = read_live_beacon_for(&citadel_dir);
    let (deadlock_check, stock_and_catalog) =
        check_deadlock_install(&citadel_dir, discovered_panorama.manifest_path.as_deref());
    let mount_check = check_mount_backend(&citadel_dir, live_beacon.as_ref());
    let gameinfo_check = check_gameinfo_gi_with_agent_running(
        &citadel_dir,
        live_beacon.is_some() || is_glamour_agent_running_for(&citadel_dir),
    );
    let panorama_check = check_panorama_ui(&discovered_panorama, stock_and_catalog.as_ref());

    // Pre-read settings read-only and inspect `cache_storage` BEFORE scanning local mods so
    // `doctor` remains strictly read-only and observes the true pre-existing cache state.
    let loaded_settings = read_settings_readonly(&opts.config_dir);
    let cache_check = check_cache_storage(&opts.cache_dir, loaded_settings.settings.cache_cap_mb);
    let (local_mods_check, local_shareable_shas) = check_local_mods(
        &citadel_dir,
        opts,
        stock_and_catalog.as_ref(),
        &loaded_settings,
        live_beacon.is_some(),
    );
    let settings = loaded_settings.settings;

    let effective_server_url = opts
        .server_url
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| settings.server_url.clone());
    let effective_bridge_url =
        derive_panorama_bridge_url(opts.bridge_url.as_deref(), &effective_server_url);

    let (bridge_check, server_check) = if opts.check_network {
        tokio::join!(
            probe_network_bridge(&effective_bridge_url),
            probe_network_server_with_slices(
                &effective_server_url,
                live_beacon.as_ref(),
                &local_shareable_shas,
            )
        )
    } else {
        (
            DoctorCheck {
                id: "network_bridge".into(),
                name: "HTTPS bridge reachability".into(),
                status: DoctorStatus::Pass,
                summary: "Skipped (offline mode; pass --check-network to probe)".into(),
                detail: Some(format!("url={effective_bridge_url}")),
                hint: Some("Re-run with --check-network to verify bridge.html availability.".into()),
            },
            DoctorCheck {
                id: "network_server".into(),
                name: "Sync server reachability".into(),
                status: DoctorStatus::Pass,
                summary: "Skipped (offline mode; pass --check-network to probe)".into(),
                detail: Some(format!("url={effective_server_url}")),
                hint: Some("Re-run with --check-network to verify sync server health.".into()),
            },
        )
    };

    let mut checks = vec![
        deadlock_check,
        mount_check,
        gameinfo_check,
        panorama_check,
        local_mods_check,
        cache_check,
        bridge_check,
        server_check,
    ];
    if let Some(live_check) =
        check_live_runtime_beacon(live_beacon.as_ref(), env!("CARGO_PKG_VERSION"))
    {
        checks.push(live_check);
    }
    let ok = !checks.iter().any(|c| c.status == DoctorStatus::Fail);

    DoctorReport {
        ok,
        platform: format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH),
        generated_at_epoch_s: unix_now_secs(),
        checks,
    }
}

type LoadedDeadlockCatalog = (Arc<VpkArchive>, Arc<HeroCatalog>);

fn check_deadlock_install(
    citadel_dir: &Path,
    manifest_path: Option<&Path>,
) -> (DoctorCheck, Option<LoadedDeadlockCatalog>) {
    if !citadel_dir.is_dir() {
        return (
            DoctorCheck {
                id: "deadlock_install".into(),
                name: "Deadlock install & VPK".into(),
                status: DoctorStatus::Fail,
                summary: format!("Citadel directory not found: {}", citadel_dir.display()),
                detail: None,
                hint: Some(
                    "Pass --citadel <DIR> or set DEADLOCK_CITADEL_DIR to Deadlock's game/citadel directory."
                        .into(),
                ),
            },
            None,
        );
    }

    let pak_path = citadel_dir.join("pak01_dir.vpk");
    let pak_size = match std::fs::metadata(&pak_path) {
        Ok(m) if m.is_file() => m.len(),
        Ok(_) => {
            return (
                DoctorCheck {
                    id: "deadlock_install".into(),
                    name: "Deadlock install & VPK".into(),
                    status: DoctorStatus::Fail,
                    summary: format!("pak01_dir.vpk is not a regular file: {}", pak_path.display()),
                    detail: None,
                    hint: Some("Verify Deadlock game files in Steam or pass --citadel <DIR>.".into()),
                },
                None,
            );
        }
        Err(e) => {
            return (
                DoctorCheck {
                    id: "deadlock_install".into(),
                    name: "Deadlock install & VPK".into(),
                    status: DoctorStatus::Fail,
                    summary: format!("pak01_dir.vpk unreadable: {e}"),
                    detail: Some(format!("path={}", pak_path.display())),
                    hint: Some("Verify Deadlock game files in Steam or pass --citadel <DIR>.".into()),
                },
                None,
            );
        }
    };

    let stock_vpk = match VpkArchive::open(&pak_path) {
        Ok(vpk) => Arc::new(vpk),
        Err(e) => {
            return (
                DoctorCheck {
                    id: "deadlock_install".into(),
                    name: "Deadlock install & VPK".into(),
                    status: DoctorStatus::Fail,
                    summary: format!("Failed to parse pak01_dir.vpk: {e}"),
                    detail: Some(format!("path={}", pak_path.display())),
                    hint: Some("Verify Deadlock game files in Steam.".into()),
                },
                None,
            );
        }
    };

    let catalog = match HeroCatalog::from_stock_vpk(&stock_vpk) {
        Ok(cat) => Arc::new(cat),
        Err(e) => {
            return (
                DoctorCheck {
                    id: "deadlock_install".into(),
                    name: "Deadlock install & VPK".into(),
                    status: DoctorStatus::Fail,
                    summary: format!("Failed to load HeroCatalog from scripts/heroes.vdata_c: {e}"),
                    detail: Some(format!(
                        "pak01_dir.vpk={} ({} entries)",
                        format_bytes(pak_size),
                        stock_vpk.entries.len()
                    )),
                    hint: Some(
                        "Deadlock may have updated its KV3/VData format or pak01_dir.vpk is corrupt."
                            .into(),
                    ),
                },
                None,
            );
        }
    };

    let hero_count = catalog.heroes.len();
    let live_client_version = read_steam_inf_client_version(&citadel_dir.join("steam.inf"));

    let mut status = DoctorStatus::Pass;
    let mut warnings: Vec<String> = Vec::new();
    let mut hints: Vec<String> = Vec::new();
    let mut detail_parts = vec![
        format!("citadel={}", citadel_dir.display()),
        format!(
            "pak01_dir.vpk={} ({} entries)",
            format_bytes(pak_size),
            stock_vpk.entries.len()
        ),
    ];
    if let Some(cv) = &live_client_version {
        detail_parts.push(format!("client={cv}"));
    }

    if hero_count < 20 {
        status = DoctorStatus::Warn;
        warnings.push(format!("only {hero_count} active heroes parsed (expected ~46)"));
        hints.push(
            "Verify Deadlock scripts/heroes.vdata_c compatibility in glamour-vrf.".into(),
        );
    }

    if let Err(e) = build_convar_8track_soundstack(&stock_vpk) {
        status = DoctorStatus::Warn;
        warnings.push(format!("sound switching is off: Deadlock's sound stack cannot be patched ({e})"));
        hints.push("Update Glamour. Skins still work until then.".into());
    }

    match manifest_path {
        Some(mpath) => match std::fs::read_to_string(mpath)
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        {
            Some(manifest) => {
                detail_parts.push(format!("manifest={}", mpath.display()));
                let mut checked_hash = false;

                // 1. Check `stock_popup_esc_menu_sha256` against live `popup_esc_menu.vxml_c` when present.
                let expected_esc_sha = manifest
                    .get("stock_popup_esc_menu_sha256")
                    .or_else(|| manifest.get("stockPopupEscMenuSha256"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());

                if let Some(expected_sha) = expected_esc_sha {
                    checked_hash = true;
                    match stock_vpk.read_entry(STOCK_POPUP_ESC_MENU_PATH) {
                        Ok(bytes) => {
                            let live_sha = sha256_bytes_hex(&bytes);
                            if !live_sha.eq_ignore_ascii_case(expected_sha) {
                                status = DoctorStatus::Warn;
                                warnings.push(format!(
                                    "Deadlock patch drift: {STOCK_POPUP_ESC_MENU_PATH} sha256 changed (manifest={} live={})",
                                    short_hash(expected_sha),
                                    short_hash(&live_sha)
                                ));
                                hints.push(
                                    "Run 'npm run rebase-stock' in panorama/ to refresh patched Panorama layouts."
                                        .into(),
                                );
                            } else {
                                detail_parts.push(format!(
                                    "popup_esc_menu_sha256=match({})",
                                    short_hash(&live_sha)
                                ));
                            }
                        }
                        Err(e) => {
                            status = DoctorStatus::Warn;
                            warnings.push(format!(
                                "Deadlock patch drift: {STOCK_POPUP_ESC_MENU_PATH} unreadable in pak01_dir.vpk ({e})"
                            ));
                            hints.push(
                                "Run 'npm run rebase-stock' in panorama/ to refresh patched Panorama layouts."
                                    .into(),
                            );
                        }
                    }
                }

                // 2. Check optional `stock_host_layout_sha256` / `stock_entry_path` / `hostLayoutPath`.
                let host_layout_path = manifest
                    .get("stock_entry_path")
                    .or_else(|| manifest.get("hostLayoutPath"))
                    .or_else(|| manifest.get("host_layout_path"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());

                let expected_host_sha = manifest
                    .get("stock_host_layout_sha256")
                    .or_else(|| manifest.get("stockHostLayoutSha256"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());

                if let Some(expected_sha) = expected_host_sha {
                    checked_hash = true;
                    let target_path = host_layout_path.unwrap_or(DEFAULT_HOST_LAYOUT_PATH);
                    match stock_vpk.read_entry(target_path) {
                        Ok(bytes) => {
                            let live_sha = sha256_bytes_hex(&bytes);
                            if !live_sha.eq_ignore_ascii_case(expected_sha) {
                                status = DoctorStatus::Warn;
                                warnings.push(format!(
                                    "Deadlock patch drift: {target_path} sha256 changed (manifest={} live={})",
                                    short_hash(expected_sha),
                                    short_hash(&live_sha)
                                ));
                                hints.push(
                                    "Run 'npm run rebase-stock' (or 'npm run build') in panorama/ to rebuild against the updated client."
                                        .into(),
                                );
                            } else {
                                detail_parts.push(format!(
                                    "host_layout_sha256=match({})",
                                    short_hash(&live_sha)
                                ));
                            }
                        }
                        Err(e) => {
                            status = DoctorStatus::Warn;
                            warnings.push(format!(
                                "Deadlock patch drift: {target_path} unreadable in pak01_dir.vpk ({e})"
                            ));
                            hints.push(
                                "Run 'npm run rebase-stock' (or 'npm run build') in panorama/."
                                    .into(),
                            );
                        }
                    }
                } else if let Some(target_path) = host_layout_path {
                    match stock_vpk.read_entry(target_path) {
                        Ok(bytes) => {
                            let live_sha = sha256_bytes_hex(&bytes);
                            detail_parts.push(format!(
                                "stock_host={target_path}({})",
                                short_hash(&live_sha)
                            ));
                        }
                        Err(e) => {
                            status = DoctorStatus::Warn;
                            warnings.push(format!(
                                "Deadlock patch drift: host layout {target_path} missing from pak01_dir.vpk ({e})"
                            ));
                            hints.push(
                                "Run 'npm run rebase-stock' (or 'npm run build') in panorama/."
                                    .into(),
                            );
                        }
                    }
                }

                // 3. Check `stock_escape_menu_sha256` and `watched_layouts` hashes when present.
                let mut watched_checked = 0usize;
                let mut watched_matched = 0usize;
                if let Some(watched) = manifest
                    .get("watched_layouts")
                    .and_then(|v| v.as_object())
                {
                    for (vpk_path, entry) in watched {
                        let Some(expected_sha) = entry
                            .get("sha256")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        else {
                            continue;
                        };
                        checked_hash = true;
                        watched_checked += 1;
                        match stock_vpk.read_entry(vpk_path) {
                            Ok(bytes) => {
                                let live_sha = sha256_bytes_hex(&bytes);
                                if !live_sha.eq_ignore_ascii_case(expected_sha) {
                                    status = DoctorStatus::Warn;
                                    warnings.push(format!(
                                        "Deadlock patch drift: {vpk_path} sha256 changed (manifest={} live={})",
                                        short_hash(expected_sha),
                                        short_hash(&live_sha)
                                    ));
                                    hints.push(
                                        "Run 'npm run rebase-stock' in panorama/ to refresh patched Panorama layouts."
                                            .into(),
                                    );
                                } else {
                                    watched_matched += 1;
                                }
                            }
                            Err(e) => {
                                status = DoctorStatus::Warn;
                                warnings.push(format!(
                                    "Deadlock patch drift: watched layout {vpk_path} unreadable ({e})"
                                ));
                                hints.push(
                                    "Run 'npm run rebase-stock' in panorama/ to refresh patched Panorama layouts."
                                        .into(),
                                );
                            }
                        }
                    }
                    if watched_checked > 0 {
                        detail_parts.push(format!(
                            "watched_layouts={watched_matched}/{watched_checked} matched"
                        ));
                    }
                } else if let Some(expected_sha) = manifest
                    .get("stock_escape_menu_sha256")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    checked_hash = true;
                    const HUD_ESCAPE_MENU_PATH: &str = "panorama/layout/hud_escape_menu.vxml_c";
                    match stock_vpk.read_entry(HUD_ESCAPE_MENU_PATH) {
                        Ok(bytes) => {
                            let live_sha = sha256_bytes_hex(&bytes);
                            if !live_sha.eq_ignore_ascii_case(expected_sha) {
                                status = DoctorStatus::Warn;
                                warnings.push(format!(
                                    "Deadlock patch drift: {HUD_ESCAPE_MENU_PATH} sha256 changed (manifest={} live={})",
                                    short_hash(expected_sha),
                                    short_hash(&live_sha)
                                ));
                                hints.push(
                                    "Run 'npm run rebase-stock' in panorama/ to refresh patched Panorama layouts."
                                        .into(),
                                );
                            } else {
                                detail_parts.push(format!(
                                    "escape_menu_sha256=match({})",
                                    short_hash(&live_sha)
                                ));
                            }
                        }
                        Err(e) => {
                            status = DoctorStatus::Warn;
                            warnings.push(format!(
                                "Deadlock patch drift: {HUD_ESCAPE_MENU_PATH} unreadable ({e})"
                            ));
                            hints.push(
                                "Run 'npm run rebase-stock' in panorama/ to refresh patched Panorama layouts."
                                    .into(),
                            );
                        }
                    }
                }

                // 4. Compare manifest `clientVersion` / `client_version` against live `steam.inf`.
                let manifest_client = manifest
                    .get("clientVersion")
                    .or_else(|| manifest.get("client_version"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unknown"));

                if let (Some(m_ver), Some(live_ver)) = (manifest_client, live_client_version.as_deref()) {
                    if m_ver != live_ver {
                        status = DoctorStatus::Warn;
                        warnings.push(format!(
                            "Deadlock client version drift: manifest built for {m_ver}, live client is {live_ver}"
                        ));
                        hints.push(
                            "Run 'npm run rebase-stock' (or 'npm run build') in panorama/ to rebuild UI assets."
                                .into(),
                        );
                    } else if !checked_hash {
                        detail_parts.push(format!("manifest_client={m_ver} (matches)"));
                    }
                }

                // 5. Inspect manifest `anchors_verified` / `drift_status` flags when present.
                let drift_status_str = manifest
                    .get("drift_status")
                    .or_else(|| manifest.get("driftStatus"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let is_no_game_build = drift_status_str
                    .is_some_and(|s| s.eq_ignore_ascii_case("SKIPPED_NO_GAME"));
                if !is_no_game_build
                    && manifest.get("anchors_verified").and_then(|v| v.as_bool()) == Some(false)
                {
                    status = DoctorStatus::Warn;
                    warnings.push("Panorama manifest reports unverified Deadlock layout anchors".into());
                    hints.push(
                        "Run 'npm run rebase-stock' in panorama/ to verify Deadlock UI anchors."
                            .into(),
                    );
                }
                if let Some(drift_status) = drift_status_str
                    && !matches!(
                        drift_status.to_ascii_lowercase().as_str(),
                        "match" | "skipped_no_game" | "clean" | "ok" | "none" | "verified" | "no_drift"
                    )
                {
                    status = DoctorStatus::Warn;
                    warnings.push(format!("Panorama manifest reports drift_status={drift_status}"));
                    hints.push(
                        "Run 'npm run rebase-stock' in panorama/ to refresh Panorama UI assets."
                            .into(),
                    );
                }
            }
            None => {
                status = DoctorStatus::Warn;
                warnings.push(format!(
                    "panorama manifest unreadable or invalid JSON: {}",
                    mpath.display()
                ));
                hints.push("Rebuild panorama assets with '(cd panorama && npm run build)'.".into());
            }
        },
        None => {
            detail_parts.push("manifest=not found (patch-drift check skipped)".into());
        }
    }

    let summary = if warnings.is_empty() {
        match &live_client_version {
            Some(cv) => format!("{hero_count} active heroes parsed (client {cv}); VPK readable"),
            None => format!("{hero_count} active heroes parsed; VPK readable"),
        }
    } else {
        format!("{hero_count} active heroes; {}", warnings.join("; "))
    };

    hints.dedup();
    let hint = if hints.is_empty() {
        None
    } else {
        Some(hints.join(" "))
    };

    (
        DoctorCheck {
            id: "deadlock_install".into(),
            name: "Deadlock install & VPK".into(),
            status,
            summary,
            detail: Some(detail_parts.join(" | ")),
            hint,
        },
        Some((stock_vpk, catalog)),
    )
}

#[cfg(target_os = "linux")]
fn check_mount_backend(citadel_dir: &Path, live_beacon: Option<&LiveBeaconInfo>) -> DoctorCheck {
    let fuse_dev = Path::new("/dev/fuse");
    let fuse_open = if !fuse_dev.exists() {
        Err("/dev/fuse does not exist".to_string())
    } else {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(fuse_dev)
            .map(|_| ())
            .map_err(|e| format!("/dev/fuse not readable/writable: {e}"))
    };

    let fusermount3 = find_executable_in_path("fusermount3");
    let fusermount = find_executable_in_path("fusermount");

    let fuse_conf_allow_other = std::fs::read_to_string("/etc/fuse.conf")
        .ok()
        .map(|raw| parse_fuse_conf_user_allow_other(&raw));

    let expected_mountpoint = citadel_dir.join("glamour");
    let legacy_mountpoint = citadel_dir.join("synclock");
    let proc_mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    let mut glamour_mounts = find_glamour_mounts(&proc_mounts, &expected_mountpoint);
    for m in find_glamour_mounts(&proc_mounts, &legacy_mountpoint) {
        if !glamour_mounts.contains(&m) {
            glamour_mounts.push(m);
        }
    }
    let enotconn = [&expected_mountpoint, &legacy_mountpoint].iter().any(|mp| {
        std::fs::metadata(mp)
            .err()
            .and_then(|e| e.raw_os_error())
            == Some(107)
    }); // ENOTCONN

    let agent_running = live_beacon.is_some() || is_glamour_agent_running_for(citadel_dir);

    let mut detail_parts = Vec::new();
    detail_parts.push(match &fuse_open {
        Ok(()) => "/dev/fuse=rw".into(),
        Err(e) => e.clone(),
    });
    if let Some(p) = &fusermount3 {
        detail_parts.push(format!("fusermount3={}", p.display()));
    } else if let Some(p) = &fusermount {
        detail_parts.push(format!("fusermount={}", p.display()));
    } else {
        detail_parts.push("fusermount3=missing".into());
    }
    detail_parts.push(match fuse_conf_allow_other {
        Some(true) => "user_allow_other=enabled".into(),
        Some(false) => "user_allow_other=disabled (not required for default mount)".into(),
        None => "/etc/fuse.conf=unreadable (user_allow_other not required for default mount)".into(),
    });
    if !glamour_mounts.is_empty() {
        let joined: Vec<String> = glamour_mounts
            .iter()
            .map(|(fs, mp)| format!("{fs}@{mp}"))
            .collect();
        detail_parts.push(format!("active_mounts=[{}]", joined.join(", ")));
    }

    if let Err(err) = fuse_open {
        return DoctorCheck {
            id: "mount_backend".into(),
            name: "Mount backend".into(),
            status: DoctorStatus::Fail,
            summary: format!("Linux FUSE unavailable ({err})"),
            detail: Some(detail_parts.join(" | ")),
            hint: Some(
                "Load the fuse kernel module ('sudo modprobe fuse') and verify /dev/fuse permissions."
                    .into(),
            ),
        };
    }

    if fusermount3.is_none() && fusermount.is_none() {
        return DoctorCheck {
            id: "mount_backend".into(),
            name: "Mount backend".into(),
            status: DoctorStatus::Fail,
            summary: "Neither fusermount3 nor fusermount found in PATH".into(),
            detail: Some(detail_parts.join(" | ")),
            hint: Some(
                "Install fuse3 (e.g. 'sudo pacman -S fuse3', 'sudo apt install fuse3', or 'sudo dnf install fuse3')."
                    .into(),
            ),
        };
    }

    if (!glamour_mounts.is_empty() || enotconn) && !agent_running {
        let target = glamour_mounts
            .first()
            .map(|(_, mp)| mp.as_str())
            .unwrap_or_else(|| expected_mountpoint.to_str().unwrap_or("citadel/glamour"));
        return DoctorCheck {
            id: "mount_backend".into(),
            name: "Mount backend".into(),
            status: DoctorStatus::Warn,
            summary: format!(
                "Stale glamour FUSE mount detected at {target} while no agent is running"
            ),
            detail: Some(detail_parts.join(" | ")),
            hint: Some(format!("Unmount with: fusermount3 -uz \"{target}\"")),
        };
    }

    if fusermount3.is_none() {
        return DoctorCheck {
            id: "mount_backend".into(),
            name: "Mount backend".into(),
            status: DoctorStatus::Warn,
            summary: "Legacy fusermount found, but fusermount3 is missing from PATH".into(),
            detail: Some(detail_parts.join(" | ")),
            hint: Some("Install fuse3 so 'fusermount3' is available for FUSE3 mounts.".into()),
        };
    }

    if let Some(beacon) = live_beacon
        && beacon.mount_mode.eq_ignore_ascii_case("direct")
    {
        detail_parts.push(format!("live_mount_mode={}", beacon.mount_mode));
        return DoctorCheck {
            id: "mount_backend".into(),
            name: "Mount backend".into(),
            status: DoctorStatus::Warn,
            summary: "Live glamour-agent fell back to static DirectMaterialized mode; other players' mods cannot load mid-match".into(),
            detail: Some(detail_parts.join(" | ")),
            hint: Some("Check FUSE3 permissions and restart Deadlock so live mounting activates.".into()),
        };
    }

    let summary = if !glamour_mounts.is_empty() && agent_running {
        "FUSE3 ready (/dev/fuse rw, fusermount3 in PATH; active agent mount present)".into()
    } else {
        "FUSE3 ready (/dev/fuse rw, fusermount3 in PATH, no stale mounts)".into()
    };

    DoctorCheck {
        id: "mount_backend".into(),
        name: "Mount backend".into(),
        status: DoctorStatus::Pass,
        summary,
        detail: Some(detail_parts.join(" | ")),
        hint: None,
    }
}

/// Parses `reg query ... /v AllowDevelopmentWithoutDevLicense` output strictly.
/// Distinguishes `0x1` / `1` from `0x10` / `0x11` and handles `\r\n` endings.
#[cfg(test)]
fn parse_windows_dev_mode_reg_output(stdout: &str) -> Option<bool> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        let mut tokens = trimmed.split_whitespace();
        let Some(name) = tokens.next() else {
            continue;
        };
        if !name.eq_ignore_ascii_case("AllowDevelopmentWithoutDevLicense") {
            continue;
        }
        let Some(kind) = tokens.next() else {
            continue;
        };
        if !kind.eq_ignore_ascii_case("REG_DWORD") {
            continue;
        }
        let Some(raw_val) = tokens.next() else {
            continue;
        };
        let parsed = if let Some(hex) = raw_val
            .strip_prefix("0x")
            .or_else(|| raw_val.strip_prefix("0X"))
        {
            u32::from_str_radix(hex, 16).ok()
        } else {
            raw_val.parse::<u32>().ok()
        };
        return parsed.map(|v| v == 1);
    }
    None
}

#[cfg(target_os = "windows")]
fn check_mount_backend(citadel_dir: &Path, live_beacon: Option<&LiveBeaconInfo>) -> DoctorCheck {
    use std::os::windows::fs::MetadataExt;
    use glamour_vfs::winfsp_fs::{WinFspDriverState, query_winfsp_driver_state};
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

    let winfsp_dll = glamour_vfs::winfsp_fs::find_winfsp_dll_path();
    let winfsp_driver = winfsp_dll.as_ref().map(|_| query_winfsp_driver_state());
    let mountpoint = citadel_dir.join("glamour");
    let agent_running = live_beacon.is_some() || is_glamour_agent_running_for(citadel_dir);
    let mp_meta = std::fs::symlink_metadata(&mountpoint).ok();
    let is_reparse = mp_meta.as_ref().is_some_and(|m| {
        m.file_type().is_symlink() || (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    });
    let stale_reparse = is_reparse && !agent_running;
    let has_non_glamour_files = !is_reparse
        && mp_meta.as_ref().is_some_and(|m| m.is_dir())
        && std::fs::read_dir(&mountpoint)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                let name = e.file_name();
                let Some(n) = name.to_str() else {
                    return true;
                };
                let low = n.to_ascii_lowercase();
                !(low == "pak01_dir.vpk"
                    || low.starts_with("pak01_dir.vpk.tmp")
                    || (low.starts_with("pak01_") && low.ends_with(".vpk")))
            });

    let (citadel_exists, citadel_writable, citadel_write_err) = probe_dir_writable(citadel_dir);
    let citadel_ready = citadel_exists && citadel_writable;

    let mut detail_parts = Vec::new();
    match (&winfsp_dll, winfsp_driver) {
        (Some(path), Some(WinFspDriverState::Running)) => {
            detail_parts.push(format!("winfsp=installed ({})", path.display()));
            detail_parts.push("winfsp_driver=running".into());
        }
        (Some(path), Some(WinFspDriverState::OnDemandReady)) => {
            detail_parts.push(format!("winfsp=installed ({})", path.display()));
            detail_parts.push("winfsp_driver=on_demand".into());
        }
        (Some(path), Some(WinFspDriverState::Disabled)) => {
            detail_parts.push(format!("winfsp=driver_disabled ({})", path.display()));
            detail_parts.push("winfsp_driver=disabled".into());
        }
        (Some(path), Some(WinFspDriverState::NotRegistered)) => {
            detail_parts.push(format!("winfsp=driver_missing ({})", path.display()));
            detail_parts.push("winfsp_driver=not_registered".into());
        }
        (Some(path), Some(WinFspDriverState::LoadError(code))) => {
            detail_parts.push(format!("winfsp=driver_error({code}) ({})", path.display()));
            detail_parts.push(format!("winfsp_driver=error({code})"));
        }
        (Some(path), _) => {
            detail_parts.push(format!("winfsp=installed ({})", path.display()));
            detail_parts.push("winfsp_driver=unknown".into());
        }
        (None, _) => detail_parts.push("winfsp=missing".into()),
    }
    if let Some(beacon) = live_beacon {
        detail_parts.push(format!("live_mount_mode={}", beacon.mount_mode));
    }
    detail_parts.push(format!(
        "direct_fallback={}",
        if citadel_ready {
            "ready".to_string()
        } else {
            format!(
                "citadel dir not writable ({})",
                citadel_write_err.as_deref().unwrap_or("missing")
            )
        }
    ));
    if stale_reparse {
        detail_parts.push(format!("stale_mountpoint={}", mountpoint.display()));
    }
    if has_non_glamour_files {
        detail_parts.push(format!("non_glamour_files={}", mountpoint.display()));
    }

    if stale_reparse {
        return DoctorCheck {
            id: "mount_backend".into(),
            name: "Mount backend".into(),
            status: DoctorStatus::Warn,
            summary: format!(
                "Stale mountpoint reparse point detected at {} while no agent is running",
                mountpoint.display()
            ),
            detail: Some(detail_parts.join(" | ")),
            hint: Some(format!(
                "Run 'glamour-agent --cleanup-gameinfo --citadel-dir \"{}\"' to clear the stale mountpoint.",
                citadel_dir.display()
            )),
        };
    }

    if has_non_glamour_files {
        return DoctorCheck {
            id: "mount_backend".into(),
            name: "Mount backend".into(),
            status: DoctorStatus::Warn,
            summary: format!(
                "{} contains non-Glamour files; WinFsp live mount will fall back to local-only mode",
                mountpoint.display()
            ),
            detail: Some(detail_parts.join(" | ")),
            hint: Some(format!(
                "Move unrelated files out of {} so WinFsp can mount live.",
                mountpoint.display()
            )),
        };
    }

    if let Some(beacon) = live_beacon
        && beacon.mount_mode.eq_ignore_ascii_case("direct")
    {
        return DoctorCheck {
            id: "mount_backend".into(),
            name: "Mount backend".into(),
            status: DoctorStatus::Warn,
            summary: "Live glamour-agent fell back to static DirectMaterialized mode; other players' mods cannot load mid-match".into(),
            detail: Some(detail_parts.join(" | ")),
            hint: Some(
                "Install or repair WinFsp in Glamour Health, reboot if prompted, and restart Deadlock."
                    .into(),
            ),
        };
    }

    if let Some(_dll) = winfsp_dll {
        match winfsp_driver {
            Some(WinFspDriverState::NotRegistered) => {
                return DoctorCheck {
                    id: "mount_backend".into(),
                    name: "Mount backend".into(),
                    status: DoctorStatus::Warn,
                    summary: "WinFsp DLL found, but the WinFsp kernel driver service is not registered; other players' mods cannot load mid-match".into(),
                    detail: Some(detail_parts.join(" | ")),
                    hint: Some(
                        "Click Install WinFsp in Glamour Health (or reboot Windows if WinFsp was just installed)."
                            .into(),
                    ),
                };
            }
            Some(WinFspDriverState::Disabled) => {
                return DoctorCheck {
                    id: "mount_backend".into(),
                    name: "Mount backend".into(),
                    status: DoctorStatus::Warn,
                    summary: "WinFsp kernel driver service is disabled; other players' mods cannot load mid-match".into(),
                    detail: Some(detail_parts.join(" | ")),
                    hint: Some(
                        "Re-enable the WinFsp service or click Install WinFsp in Glamour Health."
                            .into(),
                    ),
                };
            }
            Some(WinFspDriverState::LoadError(code)) => {
                return DoctorCheck {
                    id: "mount_backend".into(),
                    name: "Mount backend".into(),
                    status: DoctorStatus::Warn,
                    summary: format!(
                        "WinFsp kernel driver reported error {code}; other players' mods cannot load mid-match"
                    ),
                    detail: Some(detail_parts.join(" | ")),
                    hint: Some(
                        "Reboot Windows or reinstall WinFsp from Glamour Health.".into(),
                    ),
                };
            }
            _ => {
                return DoctorCheck {
                    id: "mount_backend".into(),
                    name: "Mount backend".into(),
                    status: DoctorStatus::Pass,
                    summary: "WinFsp live virtual filesystem ready (unprivileged directory mount)".into(),
                    detail: Some(detail_parts.join(" | ")),
                    hint: None,
                };
            }
        }
    }

    DoctorCheck {
        id: "mount_backend".into(),
        name: "Mount backend".into(),
        status: DoctorStatus::Warn,
        summary: "WinFsp live mod-sync driver is not installed; other players' mods cannot load mid-match".into(),
        detail: Some(detail_parts.join(" | ")),
        hint: Some(
            "Click Install WinFsp in Glamour Health, or re-run the Glamour Windows installer.".into(),
        ),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn check_mount_backend(_citadel_dir: &Path, _live_beacon: Option<&LiveBeaconInfo>) -> DoctorCheck {
    DoctorCheck {
        id: "mount_backend".into(),
        name: "Mount backend".into(),
        status: DoctorStatus::Warn,
        summary: format!(
            "Platform '{}' uses DirectMaterialized compact VPK fallback",
            std::env::consts::OS
        ),
        detail: None,
        hint: None,
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct GameInfoInspection {
    has_glamour: bool,
    has_legacy_synclock: bool,
    has_addons: bool,
    has_citadel: bool,
    has_pgi_version: bool,
}

fn inspect_gameinfo_text(raw: &str) -> GameInfoInspection {
    let mut info = GameInfoInspection::default();
    for line in raw.lines() {
        let code = line.split("//").next().unwrap_or("").trim();
        if code.is_empty() {
            continue;
        }
        let mut parts = code.split_whitespace();
        let Some(key) = parts.next() else {
            continue;
        };
        let key = key.trim_matches('"');
        if key.eq_ignore_ascii_case("PGIVersion") {
            info.has_pgi_version = true;
            continue;
        }
        if key.eq_ignore_ascii_case("Game")
            && let Some(val) = parts.next()
        {
            let val = val.trim_matches('"');
            if val.eq_ignore_ascii_case("citadel/glamour") {
                info.has_glamour = true;
            } else if val.eq_ignore_ascii_case("citadel/synclock") {
                info.has_legacy_synclock = true;
            } else if val.eq_ignore_ascii_case("citadel/addons") {
                info.has_addons = true;
            } else if val.eq_ignore_ascii_case("citadel") {
                info.has_citadel = true;
            }
        }
    }
    info
}

fn check_gameinfo_gi_with_agent_running(citadel_dir: &Path, agent_running: bool) -> DoctorCheck {
    let gi_path = citadel_dir.join("gameinfo.gi");
    let raw = match std::fs::read_to_string(&gi_path) {
        Ok(s) => s,
        Err(e) => {
            return DoctorCheck {
                id: "gameinfo_gi".into(),
                name: "gameinfo.gi cleanliness".into(),
                status: DoctorStatus::Fail,
                summary: format!("gameinfo.gi unreadable: {e}"),
                detail: Some(format!("path={}", gi_path.display())),
                hint: Some("Verify Deadlock game files in Steam or pass --citadel <DIR>.".into()),
            };
        }
    };

    let info = inspect_gameinfo_text(&raw);
    let detail = format!(
        "path={} | citadel/glamour={} | citadel/addons={} | PGIVersion={}",
        gi_path.display(),
        if info.has_glamour { "present" } else { "absent" },
        if info.has_addons {
            "present (DeadlockML compatible)"
        } else {
            "absent"
        },
        if info.has_pgi_version { "present" } else { "absent" }
    );

    if !info.has_addons && !info.has_citadel {
        return DoctorCheck {
            id: "gameinfo_gi".into(),
            name: "gameinfo.gi cleanliness".into(),
            status: DoctorStatus::Fail,
            summary: "gameinfo.gi is missing 'Game citadel/addons' and 'Game citadel' anchor lines"
                .into(),
            detail: Some(detail),
            hint: Some("Verify Deadlock game files in Steam to restore gameinfo.gi.".into()),
        };
    }

    if info.has_legacy_synclock {
        return DoctorCheck {
            id: "gameinfo_gi".into(),
            name: "gameinfo.gi cleanliness".into(),
            status: DoctorStatus::Warn,
            summary:
                "Stale legacy 'Game citadel/synclock' entry present in gameinfo.gi"
                    .into(),
            detail: Some(detail),
            hint: Some(format!(
                "Run 'glamour-agent --cleanup-gameinfo --citadel-dir \"{}\"' to remove the legacy SyncLock entry.",
                citadel_dir.display()
            )),
        };
    }

    if info.has_glamour {
        if agent_running {
            return DoctorCheck {
                id: "gameinfo_gi".into(),
                name: "gameinfo.gi cleanliness".into(),
                status: DoctorStatus::Pass,
                summary: "Game citadel/glamour active (owned by running glamour-agent)".into(),
                detail: Some(detail),
                hint: None,
            };
        }
        return DoctorCheck {
            id: "gameinfo_gi".into(),
            name: "gameinfo.gi cleanliness".into(),
            status: DoctorStatus::Warn,
            summary:
                "Stale 'Game citadel/glamour' entry present in gameinfo.gi while no agent is running"
                    .into(),
            detail: Some(detail),
            hint: Some(format!(
                "Run 'glamour-agent --cleanup-gameinfo --citadel-dir \"{}\"' to restore gameinfo.gi.",
                citadel_dir.display()
            )),
        };
    }

    let summary = if info.has_addons {
        "Clean (no stale citadel/glamour entry; citadel/addons search path present)".into()
    } else {
        "Clean (no stale citadel/glamour entry; citadel/addons absent, will anchor above citadel)"
            .into()
    };

    DoctorCheck {
        id: "gameinfo_gi".into(),
        name: "gameinfo.gi cleanliness".into(),
        status: DoctorStatus::Pass,
        summary,
        detail: Some(detail),
        hint: None,
    }
}

#[derive(Debug, Default)]
struct DiscoveredPanorama {
    files_dir: Option<PathBuf>,
    vpk_path: Option<PathBuf>,
    manifest_path: Option<PathBuf>,
}

fn dir_has_compiled_panorama_assets(dir: &Path, depth: usize) -> bool {
    if depth > 6 {
        return false;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let p = entry.path();
        if ft.is_dir() {
            if dir_has_compiled_panorama_assets(&p, depth + 1) {
                return true;
            }
        } else if ft.is_file()
            && p.file_name().and_then(|s| s.to_str()).is_some_and(|n| {
                let low = n.to_ascii_lowercase();
                low.ends_with(".vjs_c")
                    || low.ends_with(".vxml_c")
                    || low.ends_with(".vcss_c")
                    || low.ends_with(".vts_c")
            })
        {
            return true;
        }
    }
    false
}

fn inspect_panorama_candidate(candidate: &Path) -> DiscoveredPanorama {
    let mut found = DiscoveredPanorama::default();
    if candidate.is_file() {
        if candidate
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("vpk"))
        {
            found.vpk_path = Some(candidate.to_path_buf());
        }
        if let Some(parent) = candidate.parent() {
            let m = parent.join("manifest.json");
            if m.is_file() {
                found.manifest_path = Some(m);
            }
            let f = parent.join("files");
            if f.is_dir() && dir_has_compiled_panorama_assets(&f, 0) {
                found.files_dir = Some(f);
            }
        }
        return found;
    }

    if !candidate.is_dir() {
        return found;
    }

    let nested_files = candidate.join("files");
    if nested_files.is_dir() && dir_has_compiled_panorama_assets(&nested_files, 0) {
        found.files_dir = Some(nested_files);
        for vpk_name in ["glamour_ui_dir.vpk", "glamour_ui.vpk"] {
            let p = candidate.join(vpk_name);
            if p.is_file() {
                found.vpk_path = Some(p);
                break;
            }
        }
        let m = candidate.join("manifest.json");
        if m.is_file() {
            found.manifest_path = Some(m);
        }
        return found;
    }

    if dir_has_compiled_panorama_assets(candidate, 0) {
        found.files_dir = Some(candidate.to_path_buf());
    }
    for dir in [Some(candidate), candidate.parent()].into_iter().flatten() {
        if found.vpk_path.is_none() {
            for vpk_name in ["glamour_ui_dir.vpk", "glamour_ui.vpk"] {
                let p = dir.join(vpk_name);
                if p.is_file() {
                    found.vpk_path = Some(p);
                    break;
                }
            }
        }
        if found.manifest_path.is_none() {
            let m = dir.join("manifest.json");
            if m.is_file() {
                found.manifest_path = Some(m);
            }
        }
    }
    found
}

fn discover_panorama_assets(explicit_dir: Option<&Path>) -> DiscoveredPanorama {
    if let Some(p) = explicit_dir {
        return inspect_panorama_candidate(p);
    }
    if let Some(env_dir) =
        crate::config::env_var_with_legacy("GLAMOUR_PANORAMA_DIR", "SYNCLOCK_PANORAMA_DIR")
    {
        return inspect_panorama_candidate(Path::new(&env_dir));
    }

    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        for anc in cwd.ancestors().take(6) {
            roots.push(anc.to_path_buf());
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        for anc in exe_dir.ancestors().take(6) {
            roots.push(anc.to_path_buf());
        }
    }
    if let Ok(xdg_data) = std::env::var("XDG_DATA_HOME")
        && !xdg_data.trim().is_empty()
    {
        roots.push(PathBuf::from(xdg_data).join("glamour"));
    }
    if let Ok(home) = std::env::var("HOME") {
        roots.push(PathBuf::from(home).join(".local/share/glamour"));
    }
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        roots.push(PathBuf::from(local_app).join("Glamour"));
    }

    for root in roots {
        let dist = root.join("panorama").join("dist");
        if dist.is_dir() {
            let found = inspect_panorama_candidate(&dist);
            if found.files_dir.is_some() || found.vpk_path.is_some() {
                return found;
            }
        }
        for vpk_name in ["glamour_ui_dir.vpk", "glamour_ui.vpk"] {
            let vpk = root.join(vpk_name);
            if vpk.is_file() {
                return inspect_panorama_candidate(&vpk);
            }
        }
    }

    DiscoveredPanorama::default()
}

fn check_panorama_ui(
    found: &DiscoveredPanorama,
    stock_and_catalog: Option<&(Arc<VpkArchive>, Arc<HeroCatalog>)>,
) -> DoctorCheck {
    if let Some(files_dir) = &found.files_dir {
        let loaded = load_panorama_files(files_dir, 38471, "doctor-probe");
        if !loaded.is_empty() {
            let total_bytes: u64 = loaded.values().map(|v| v.len() as u64).sum();
            let compiled_count = loaded
                .keys()
                .filter(|k| {
                    k.ends_with(".vxml_c")
                        || k.ends_with(".vcss_c")
                        || k.ends_with(".vjs_c")
                        || k.ends_with(".vts_c")
                })
                .count();
            let has_host_layout = loaded.contains_key(DEFAULT_HOST_LAYOUT_PATH)
                || loaded.contains_key(STOCK_POPUP_ESC_MENU_PATH);
            let has_glamour_script = loaded.contains_key("panorama/scripts/glamour.vjs_c");

            let mut detail_parts = vec![
                format!("dir={}", files_dir.display()),
                format!("compiled={compiled_count}/{}", loaded.len()),
                format!("size={}", format_bytes(total_bytes)),
            ];
            if let Some(vpk) = &found.vpk_path
                && let Ok(meta) = std::fs::metadata(vpk)
            {
                detail_parts.push(format!("vpk={} ({})", vpk.display(), format_bytes(meta.len())));
            }

            if !has_host_layout {
                if has_glamour_script && let Some((stock, _)) = stock_and_catalog {
                    match stock
                        .read_entry(HOST_LAYOUT_PATH)
                        .and_then(|raw| patch_host_layout_scripts(&raw))
                    {
                        Ok(patched) => {
                            detail_parts.push(format!(
                                "host_layout=runtime-patch ({})",
                                format_bytes(patched.len() as u64)
                            ));
                            return DoctorCheck {
                                id: "panorama_ui".into(),
                                name: "Panorama UI bundle".into(),
                                status: DoctorStatus::Pass,
                                summary: format!(
                                    "{} compiled UI file(s) ({}); runtime stock host layout patch verified",
                                    loaded.len(),
                                    format_bytes(total_bytes)
                                ),
                                detail: Some(detail_parts.join(" | ")),
                                hint: None,
                            };
                        }
                        Err(err) => {
                            return DoctorCheck {
                                id: "panorama_ui".into(),
                                name: "Panorama UI bundle".into(),
                                status: DoctorStatus::Warn,
                                summary: format!(
                                    "{} UI file(s) ({}), and runtime host layout patch failed: {err}",
                                    loaded.len(),
                                    format_bytes(total_bytes)
                                ),
                                detail: Some(detail_parts.join(" | ")),
                                hint: Some(
                                    "Run '(cd panorama && npm run build)' with Deadlock installed or inspect pak01_dir.vpk."
                                        .into(),
                                ),
                            };
                        }
                    }
                }
                return DoctorCheck {
                    id: "panorama_ui".into(),
                    name: "Panorama UI bundle".into(),
                    status: DoctorStatus::Warn,
                    summary: format!(
                        "{} UI file(s) ({}), and host layout patch could not be verified without pak01_dir.vpk",
                        loaded.len(),
                        format_bytes(total_bytes)
                    ),
                    detail: Some(detail_parts.join(" | ")),
                    hint: Some(
                        "glamour-agent patches hud_personal_best.vxml_c at runtime when pak01_dir.vpk is present."
                            .into(),
                    ),
                };
            }

            return DoctorCheck {
                id: "panorama_ui".into(),
                name: "Panorama UI bundle".into(),
                status: DoctorStatus::Pass,
                summary: format!(
                    "{} compiled UI file(s) ({}) with patched host layout",
                    loaded.len(),
                    format_bytes(total_bytes)
                ),
                detail: Some(detail_parts.join(" | ")),
                hint: None,
            };
        }
    }

    if let Some(vpk_path) = &found.vpk_path {
        let size = std::fs::metadata(vpk_path).map(|m| m.len()).unwrap_or(0);
        return match VpkArchive::open(vpk_path) {
            Ok(vpk) => {
                let has_host_layout = vpk.contains(DEFAULT_HOST_LAYOUT_PATH)
                    || vpk.contains(STOCK_POPUP_ESC_MENU_PATH);
                let runtime_patch_ok = !has_host_layout
                    && vpk.contains("panorama/scripts/glamour.vjs_c")
                    && stock_and_catalog.is_some_and(|(stock, _)| {
                        stock
                            .read_entry(HOST_LAYOUT_PATH)
                            .and_then(|raw| patch_host_layout_scripts(&raw))
                            .is_ok()
                    });
                let ok = has_host_layout || runtime_patch_ok;
                DoctorCheck {
                    id: "panorama_ui".into(),
                    name: "Panorama UI bundle".into(),
                    status: if ok {
                        DoctorStatus::Pass
                    } else {
                        DoctorStatus::Warn
                    },
                    summary: if runtime_patch_ok {
                        format!(
                            "Standalone UI VPK found ({} entries, {}); runtime stock host layout patch verified",
                            vpk.entries.len(),
                            format_bytes(size)
                        )
                    } else {
                        format!(
                            "Standalone UI VPK found ({} entries, {})",
                            vpk.entries.len(),
                            format_bytes(size)
                        )
                    },
                    detail: Some(format!("vpk={}", vpk_path.display())),
                    hint: if ok {
                        None
                    } else {
                        Some("Rebuild panorama/ with Deadlock installed to include host layout patch.".into())
                    },
                }
            }
            Err(e) => DoctorCheck {
                id: "panorama_ui".into(),
                name: "Panorama UI bundle".into(),
                status: DoctorStatus::Fail,
                summary: format!("Failed to read Panorama UI VPK: {e}"),
                detail: Some(format!("vpk={}", vpk_path.display())),
                hint: Some("Rebuild panorama assets with '(cd panorama && npm run build)'.".into()),
            },
        };
    }

    DoctorCheck {
        id: "panorama_ui".into(),
        name: "Panorama UI bundle".into(),
        status: DoctorStatus::Warn,
        summary: "Compiled Panorama UI assets not found (panorama/dist/files or glamour_ui_dir.vpk)"
            .into(),
        detail: None,
        hint: Some(
            "Run '(cd panorama && npm ci && npm run build)' or pass --panorama-dir <PATH>.".into(),
        ),
    }
}

struct LoadedSettingsReadonly {
    settings: GlamourSettings,
    config_state: &'static str,
    warnings: Vec<String>,
    hints: Vec<String>,
}

fn read_settings_readonly(config_dir: &Path) -> LoadedSettingsReadonly {
    let settings_path = config_dir.join("settings.json");
    let mut warnings = Vec::new();
    let mut hints = Vec::new();
    if settings_path.is_file() {
        match std::fs::read_to_string(&settings_path) {
            Ok(raw) => match GlamourSettings::from_json_str(&raw) {
                Ok(s) => LoadedSettingsReadonly {
                    settings: s,
                    config_state: "loaded",
                    warnings,
                    hints,
                },
                Err(e) => {
                    warnings.push(format!("settings.json parse error ({e}); using defaults"));
                    hints.push(format!(
                        "Fix or remove malformed config at {}",
                        settings_path.display()
                    ));
                    LoadedSettingsReadonly {
                        settings: GlamourSettings::default(),
                        config_state: "invalid; using defaults",
                        warnings,
                        hints,
                    }
                }
            },
            Err(e) => {
                warnings.push(format!("settings.json unreadable ({e}); using defaults"));
                LoadedSettingsReadonly {
                    settings: GlamourSettings::default(),
                    config_state: "unreadable; using defaults",
                    warnings,
                    hints,
                }
            }
        }
    } else {
        LoadedSettingsReadonly {
            settings: GlamourSettings::default(),
            config_state: "not created; using defaults",
            warnings,
            hints,
        }
    }
}

const CRASH_RULE: &str = "A mod is blocked after two consecutive crash sessions in which it was loaded. The block expires after 7 days or when you select Allow again in Settings.";

fn describe_sentinel(path: &Path, active: bool, warnings: &mut Vec<String>) -> String {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Sentinel {
        Crash {
            #[serde(rename = "id")]
            _id: String,
            #[serde(rename = "timestamp")]
            _timestamp: u64,
            read_hashes: std::collections::BTreeSet<String>,
        },
        Mounted(Vec<String>),
    }
    match std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()) {
        Some(Sentinel::Crash { read_hashes, .. }) => {
            let count = read_hashes.len();
            warnings.push(format!("Crash record contains {count} peer slice(s). {CRASH_RULE}"));
            format!("crash recorded ({count} peer slices read)")
        }
        Some(Sentinel::Mounted(list)) if active => format!("active ({} peer slices mounted)", list.len()),
        Some(Sentinel::Mounted(_)) => "legacy mount list ignored".into(),
        None => {
            warnings.push("unreadable crash sentinel active_peers.json present".into());
            "dirty (unreadable)".into()
        }
    }
}

fn check_local_mods(
    citadel_dir: &Path,
    opts: &DoctorOptions,
    stock_and_catalog: Option<&(Arc<VpkArchive>, Arc<HeroCatalog>)>,
    loaded: &LoadedSettingsReadonly,
    live_beacon_active: bool,
) -> (DoctorCheck, Vec<String>) {
    let settings_path = opts.config_dir.join("settings.json");
    let mut warnings = loaded.warnings.clone();
    let mut hints = loaded.hints.clone();
    let settings = &loaded.settings;
    let config_state = loaded.config_state;

    let sharing_mode = if !settings.enabled {
        "disabled"
    } else if settings.streamer_sfw_only {
        "streamer-sfw-only"
    } else if settings.allow_stranger_custom_skins && settings.allow_stranger_custom_audio {
        "open (stranger skins + audio allowed)"
    } else if settings.allow_stranger_custom_skins {
        "partial (stranger skins allowed)"
    } else if settings.allow_stranger_custom_audio {
        "partial (stranger audio allowed)"
    } else {
        "public-safe (indexed + trusted peers)"
    };

    let effective_server = opts
        .server_url
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&settings.server_url);

    let sentinel_path = opts.cache_dir.join("active_peers.json");
    let sentinel_state = if sentinel_path.exists() {
        let active = live_beacon_active || is_glamour_agent_running_for(citadel_dir);
        describe_sentinel(&sentinel_path, active, &mut warnings)
    } else {
        "clean".into()
    };

    let addons_dir = citadel_dir.join("addons");
    let library_dir = opts.config_dir.join("library");
    let quarantine_count = settings.quarantined_hashes.len();
    if quarantine_count > 0 {
        let noun = if quarantine_count == 1 { "file" } else { "files" };
        warnings.push(format!("{quarantine_count} peer {noun} in crash quarantine"));
        hints.push(format!(
            "Glamour blocked {quarantine_count} peer {noun} after repeated crashes. {CRASH_RULE}"
        ));
    }

    let mut scan_dir = |dir: &Path| {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("vpk"))
                && path.is_symlink()
                && !path.is_file()
            {
                warnings.push(format!("broken VPK link {}", path.display()));
                let name = entry.file_name();
                hints.push(format!("Restore the file linked by {} and rescan.", name.to_string_lossy()));
            }
        }
        let mut paths = crate::library::list_mod_vpks(dir).unwrap_or_default();
        paths.sort();
        paths
    };
    let addons_vpks = scan_dir(&addons_dir);
    let library_vpks = scan_dir(&library_dir);
    let total_vpks = addons_vpks.len() + library_vpks.len();

    for path in addons_vpks.iter().chain(library_vpks.iter()) {
        if let Err(e) = crate::library::validate_vpk_dir_header(path) {
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("unknown.vpk");
            warnings.push(format!("{name}: unreadable VPK ({e})"));
        }
    }

    let mut valid_hero_mods = 0usize;
    let mut local_only_mods = 0usize;
    let mut corrupt_hero_mods = 0usize;
    let mut heroes_covered = 0usize;
    let mut scan_skipped = false;
    let mut scan_stats: Option<crate::library::ScanStats> = None;
    let mut shareable_raw_shas: Vec<String> = Vec::new();

    if let Some((stock, catalog)) = stock_and_catalog {
        let mut sound_plans = BTreeMap::new();
        for (slug, hero) in &catalog.heroes {
            if let Some(se_path) = &hero.roots.hero_soundevents_c
                && let Ok(plan) = HeroSoundSlotPlan::build_lazy_for_catalog(
                    stock,
                    catalog,
                    slug,
                    se_path,
                    crate::engine::NUM_ROTATING_GENS,
                )
            {
                sound_plans.insert(slug.clone(), plan);
            }
        }
        match LocalModLibrary::scan_with_cache_readonly(
            stock,
            catalog,
            &sound_plans,
            &addons_dir,
            &library_dir,
            &SafetyPolicy::default(),
            Some(&opts.cache_dir),
        ) {
            Ok((lib, stats)) => {
                scan_stats = Some(stats);
                heroes_covered = lib.by_hero.len();
                if heroes_covered == 0
                    && settings.local_selected_skin.values()
                        .chain(settings.local_selected_audio.values())
                        .chain(settings.local_selected_mod.values())
                        .any(Option::is_some)
                {
                    warnings.push("saved hero mods are missing".into());
                    hints.push("No installed hero mods match your saved selections. Add the VPKs to your library and rescan.".into());
                }
                for (slug, mods) in &lib.by_hero {
                    for m in mods {
                        if m.corrupt {
                            corrupt_hero_mods += 1;
                            let note = m
                                .safety_reason
                                .as_deref()
                                .or_else(|| m.safety_notes.first().map(String::as_str))
                                .unwrap_or("corrupt or unsupported asset");
                            warnings.push(format!(
                                "{slug}/{} blocked ({note})",
                                m.display_name
                            ));
                        } else {
                            valid_hero_mods += 1;
                            if m.is_local_only() {
                                local_only_mods += 1;
                            } else if shareable_raw_shas.len() < 8
                                && settings.is_hero_shared(slug)
                                && !m.raw_vpk_sha256.is_empty()
                                && !shareable_raw_shas.contains(&m.raw_vpk_sha256)
                            {
                                shareable_raw_shas.push(m.raw_vpk_sha256.clone());
                            }
                        }
                    }
                }
            }
            Err(e) => {
                warnings.push(format!("mod library scan error: {e}"));
            }
        }
    } else {
        scan_skipped = true;
    }

    let mut detail_parts = vec![
        format!("config={} ({config_state})", settings_path.display()),
        format!("server={effective_server}"),
        format!("sharing={sharing_mode}"),
        format!("quarantined={}", settings.quarantined_hashes.len()),
        format!("sentinel={sentinel_state}"),
        format!(
            "vpks={} (addons={}, library={}, local_only={})",
            total_vpks,
            addons_vpks.len(),
            library_vpks.len(),
            local_only_mods
        ),
    ];
    if let Some(stats) = scan_stats {
        detail_parts.push(format!("scan_ms={}", stats.elapsed_ms));
        detail_parts.push(format!("cache_hits={}", stats.cache_hits));
        detail_parts.push(format!("cache_misses={}", stats.cache_misses));
    }
    if !warnings.is_empty() {
        let preview: Vec<&str> = warnings.iter().take(3).map(String::as_str).collect();
        let more = warnings.len().saturating_sub(preview.len());
        if more > 0 {
            detail_parts.push(format!("warnings=[{}; +{more} more]", preview.join("; ")));
        } else {
            detail_parts.push(format!("warnings=[{}]", preview.join("; ")));
        }
    }

    let status = if warnings.is_empty() {
        DoctorStatus::Pass
    } else {
        DoctorStatus::Warn
    };

    let mut summary = if scan_skipped {
        format!(
            "Config {config_state}; {total_vpks} VPK(s) found (hero classification skipped without pak01_dir.vpk)"
        )
    } else if corrupt_hero_mods > 0 {
        format!(
            "{total_vpks} VPK(s) scanned: {valid_hero_mods} playable hero mod(s) ({local_only_mods} local-only) across {heroes_covered} hero(es), {corrupt_hero_mods} corrupt; sentinel {sentinel_state}"
        )
    } else {
        format!(
            "{total_vpks} VPK(s) scanned: {valid_hero_mods} playable hero mod(s) ({local_only_mods} local-only) across {heroes_covered} hero(es); sentinel {sentinel_state}"
        )
    };

    if quarantine_count > 0 {
        summary.push_str(&format!("; {quarantine_count} peer file(s) quarantined"));
    }
    if corrupt_hero_mods > 0 {
        hints.push(
            "Review corrupt VPKs in citadel/addons/ or library/; corrupt mods are blocked locally and during sync."
                .into(),
        );
    }

    (
        DoctorCheck {
            id: "local_mods".into(),
            name: "Local mod library & config".into(),
            status,
            summary,
            detail: Some(detail_parts.join(" | ")),
            hint: if hints.is_empty() {
                None
            } else {
                Some(hints.join(" "))
            },
        },
        shareable_raw_shas,
    )
}

fn check_cache_storage(cache_dir: &Path, cache_cap_mb: u64) -> DoctorCheck {
    let (dir_exists, writable, write_err) = probe_dir_writable(cache_dir);
    let blobs_dir = cache_dir.join("blobs");
    let blob_count = std::fs::read_dir(&blobs_dir)
        .ok()
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| {
                    e.file_name()
                        .to_str()
                        .is_some_and(|n| n.ends_with(".vpk"))
                })
                .count()
        })
        .unwrap_or(0);
    let total_bytes = dir_total_bytes(cache_dir);
    let total_mb = total_bytes as f64 / (1024.0 * 1024.0);
    let cap_bytes = cache_cap_mb.saturating_mul(1024 * 1024);

    let detail = format!(
        "dir={} ({}) | blobs={blob_count} | size={total_mb:.2} MiB / {cache_cap_mb} MiB cap",
        cache_dir.display(),
        if dir_exists {
            "exists"
        } else {
            "not created yet"
        }
    );

    if !writable {
        return DoctorCheck {
            id: "cache_storage".into(),
            name: "Cache & storage".into(),
            status: DoctorStatus::Fail,
            summary: format!(
                "Cache directory not writable: {}",
                write_err.unwrap_or_else(|| "permission denied".into())
            ),
            detail: Some(detail),
            hint: Some(
                "Check directory permissions or set XDG_CACHE_HOME / LOCALAPPDATA to a writable location."
                    .into(),
            ),
        };
    }

    if cache_cap_mb > 0 && total_bytes > cap_bytes {
        return DoctorCheck {
            id: "cache_storage".into(),
            name: "Cache & storage".into(),
            status: DoctorStatus::Warn,
            summary: format!(
                "Writable, but cache ({total_mb:.2} MiB, {blob_count} blobs) exceeds {cache_cap_mb} MiB cap"
            ),
            detail: Some(detail),
            hint: Some(
                "Old blobs will be LRU-evicted on next download, or raise cacheCapMb in settings.json."
                    .into(),
            ),
        };
    }

    DoctorCheck {
        id: "cache_storage".into(),
        name: "Cache & storage".into(),
        status: DoctorStatus::Pass,
        summary: format!(
            "Writable ({blob_count} cached blob(s), {total_mb:.2} MiB / {cache_cap_mb} MiB cap)"
        ),
        detail: Some(detail),
        hint: None,
    }
}

async fn read_bounded_body(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> std::result::Result<(Vec<u8>, bool), reqwest::Error> {
    let mut out = Vec::new();
    let mut truncated = false;
    while let Some(chunk) = resp.chunk().await? {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            let take = max_bytes.saturating_sub(out.len());
            out.extend_from_slice(&chunk[..take]);
            truncated = true;
            break;
        }
        out.extend_from_slice(&chunk);
    }
    Ok((out, truncated))
}

fn validate_glamour_server_health_json(body: &[u8]) -> std::result::Result<(), String> {
    let parsed: serde_json::Value =
        serde_json::from_slice(body).map_err(|e| format!("invalid JSON: {e}"))?;
    let ok = parsed
        .get("ok")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let service = parsed
        .get("service")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if ok && service == "glamour-server" {
        Ok(())
    } else {
        Err(format!(
            "unexpected health payload (expected ok=true, service='glamour-server'; got ok={ok}, service='{service}')"
        ))
    }
}

async fn probe_network_bridge(bridge_url: &str) -> DoctorCheck {
    let client = match reqwest::Client::builder().timeout(NETWORK_TIMEOUT).build() {
        Ok(c) => c,
        Err(e) => {
            return DoctorCheck {
                id: "network_bridge".into(),
                name: "HTTPS bridge reachability".into(),
                status: DoctorStatus::Fail,
                summary: format!("Failed to initialize HTTP client: {e}"),
                detail: Some(format!("url={bridge_url}")),
                hint: None,
            };
        }
    };

    let t0 = Instant::now();
    match client.get(bridge_url).send().await {
        Ok(resp) => {
            let status_code = resp.status();
            let elapsed_ms = t0.elapsed().as_millis();
            if status_code != reqwest::StatusCode::OK {
                return DoctorCheck {
                    id: "network_bridge".into(),
                    name: "HTTPS bridge reachability".into(),
                    status: DoctorStatus::Fail,
                    summary: format!("HTTP {status_code} from bridge URL ({elapsed_ms} ms)"),
                    detail: Some(format!("url={bridge_url}")),
                    hint: Some(
                        "Verify bridge.html hosting or pass --bridge-url <URL>.".into(),
                    ),
                };
            }
            let (body_bytes, truncated) =
                match read_bounded_body(resp, MAX_DOCTOR_HTTP_BODY_BYTES).await {
                    Ok(v) => v,
                    Err(e) => {
                        return DoctorCheck {
                            id: "network_bridge".into(),
                            name: "HTTPS bridge reachability".into(),
                            status: DoctorStatus::Fail,
                            summary: format!("Failed reading bridge response body: {e}"),
                            detail: Some(format!("url={bridge_url}")),
                            hint: Some(
                                "Verify bridge.html hosting or pass --bridge-url <URL>.".into(),
                            ),
                        };
                    }
                };
            let body = String::from_utf8_lossy(&body_bytes);
            let valid_body = body.contains("GLAMOUR_READY");
            if !valid_body {
                return DoctorCheck {
                    id: "network_bridge".into(),
                    name: "HTTPS bridge reachability".into(),
                    status: DoctorStatus::Fail,
                    summary: format!(
                        "HTTP 200 ({elapsed_ms} ms), but response body is missing GLAMOUR_READY bridge marker"
                    ),
                    detail: Some(format!(
                        "url={bridge_url} | bytes={}{}",
                        body_bytes.len(),
                        if truncated { " (capped at 64 KiB)" } else { "" }
                    )),
                    hint: Some("Check the target URL or override with --bridge-url <URL>.".into()),
                };
            }
            DoctorCheck {
                id: "network_bridge".into(),
                name: "HTTPS bridge reachability".into(),
                status: DoctorStatus::Pass,
                summary: format!("HTTP 200 OK ({elapsed_ms} ms, {} bytes)", body_bytes.len()),
                detail: Some(format!("url={bridge_url}")),
                hint: None,
            }
        }
        Err(e) => DoctorCheck {
            id: "network_bridge".into(),
            name: "HTTPS bridge reachability".into(),
            status: DoctorStatus::Fail,
            summary: format!("Bridge probe failed: {e}"),
            detail: Some(format!("url={bridge_url}")),
            hint: Some(
                "Check internet connectivity/TLS or override with --bridge-url <URL>.".into(),
            ),
        },
    }
}

#[cfg(test)]
async fn probe_network_server(server_url: &str) -> DoctorCheck {
    probe_network_server_with_slices(server_url, None, &[]).await
}

fn extract_r2_slice_hashes_from_published(val: &serde_json::Value) -> Vec<String> {
    let mut hashes: Vec<String> = Vec::new();
    let Some(arr) = val.get("slices").and_then(|v| v.as_array()) else {
        return hashes;
    };
    let push_if_r2 = |hashes: &mut Vec<String>, obj: &serde_json::Value| {
        if hashes.len() >= 16 {
            return;
        }
        let source = obj.get("source").and_then(|s| s.as_str()).unwrap_or("");
        let sha = obj
            .get("sliceSha256")
            .and_then(|s| s.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let is_r2 = source == "r2"
            || obj
                .get("downloadUrl")
                .and_then(|u| u.as_str())
                .is_some_and(|u| u.contains("/v1/slices/"));
        if is_r2
            && sha.len() == 64
            && sha.bytes().all(|b| b.is_ascii_hexdigit())
            && !hashes.contains(&sha)
        {
            hashes.push(sha);
        }
    };
    // Check audio before the bounded sample fills up with skins from broad packs.
    for item in arr {
        if let Some(audio_layer) = item.get("audioLayer") {
            push_if_r2(&mut hashes, audio_layer);
        } else if item.get("hasAudio").and_then(|v| v.as_bool()) == Some(true) {
            push_if_r2(&mut hashes, item);
        }
    }
    for item in arr {
        push_if_r2(&mut hashes, item);
        if hashes.len() >= 16 {
            break;
        }
    }
    hashes
}

async fn collect_published_r2_slice_hashes(
    client: &reqwest::Client,
    base_url: &str,
    live_beacon: Option<&LiveBeaconInfo>,
    local_shareable_shas: &[String],
) -> Vec<String> {
    let mut hashes: Vec<String> = Vec::new();
    if let Some(beacon) = live_beacon
        && beacon.port > 0
        && !beacon.token.is_empty()
    {
        let published_url = format!(
            "http://127.0.0.1:{}/api/published?token={}",
            beacon.port, beacon.token
        );
        if let Ok(resp) = client.get(&published_url).send().await
            && resp.status().is_success()
            && let Ok(val) = resp.json::<serde_json::Value>().await
        {
            return extract_r2_slice_hashes_from_published(&val);
        }
    }

    // Fallback when no live agent is running: probe active shareable raw VPK hashes against
    // `/v1/resolve-hash` and verify any R2-indexed slice via `HEAD /v1/slices/<sha>`.
    for raw_sha in local_shareable_shas.iter().take(8) {
        let sha = raw_sha.trim().to_ascii_lowercase();
        if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        if let Ok(resp) = client
            .post(format!("{base_url}/v1/resolve-hash"))
            .json(&serde_json::json!({ "sha256": sha }))
            .send()
            .await
            && resp.status().is_success()
            && let Ok(val) = resp.json::<serde_json::Value>().await
            && val.get("found").and_then(|b| b.as_bool()) == Some(true)
            && let Some(entry) = val.get("entry")
        {
            let source = entry.get("source").and_then(|s| s.as_str()).unwrap_or("");
            let blocked = entry.get("blocked").and_then(|b| b.as_bool()).unwrap_or(false);
            if !blocked && source == "r2" && !hashes.contains(&sha) {
                hashes.push(sha);
            }
        }
    }
    hashes
}

async fn verify_published_slices_head(
    client: &reqwest::Client,
    base_url: &str,
    slice_shas: &[String],
) -> (usize, Vec<(String, String)>) {
    let mut checked = 0usize;
    let mut missing = Vec::new();
    for sha in slice_shas {
        checked += 1;
        let url = format!("{base_url}/v1/slices/{sha}");
        match client.head(&url).send().await {
            Ok(resp)
                if resp.status().is_success()
                    || resp.status() == reqwest::StatusCode::NOT_MODIFIED => {}
            Ok(resp) => {
                missing.push((
                    short_prefix(sha, 12),
                    format!("HTTP {}", resp.status().as_u16()),
                ));
            }
            Err(e) => {
                missing.push((short_prefix(sha, 12), format!("transport error ({e})")));
            }
        }
    }
    (checked, missing)
}

async fn finalize_healthy_server_check(
    client: &reqwest::Client,
    base_url: &str,
    probed_url: &str,
    elapsed_ms: u128,
    live_beacon: Option<&LiveBeaconInfo>,
    local_shareable_shas: &[String],
) -> DoctorCheck {
    let slice_shas =
        collect_published_r2_slice_hashes(client, base_url, live_beacon, local_shareable_shas)
            .await;
    if slice_shas.is_empty() {
        return DoctorCheck {
            id: "network_server".into(),
            name: "Sync server reachability".into(),
            status: DoctorStatus::Pass,
            summary: format!("HTTP 200 OK ({elapsed_ms} ms, glamour-server verified)"),
            detail: Some(format!("url={probed_url}")),
            hint: None,
        };
    }

    let (checked, missing) = verify_published_slices_head(client, base_url, &slice_shas).await;
    if missing.is_empty() {
        return DoctorCheck {
            id: "network_server".into(),
            name: "Sync server reachability".into(),
            status: DoctorStatus::Pass,
            summary: format!(
                "HTTP 200 OK ({elapsed_ms} ms, {checked}/{checked} published slice(s) verified)"
            ),
            detail: Some(format!(
                "url={probed_url} | slices_verified={checked}/{checked}"
            )),
            hint: None,
        };
    }

    let missing_desc: Vec<String> = missing
        .iter()
        .take(4)
        .map(|(sha, status)| format!("{sha}:{status}"))
        .collect();
    DoctorCheck {
        id: "network_server".into(),
        name: "Sync server reachability".into(),
        status: DoctorStatus::Warn,
        summary: format!(
            "Sync server responded ({elapsed_ms} ms), but {}/{checked} published mod slice(s) failed availability check",
            missing.len()
        ),
        detail: Some(format!(
            "url={probed_url} | slices_missing={}/{checked} | missing=[{}]",
            missing.len(),
            missing_desc.join(", ")
        )),
        hint: Some(
            "Restart Deadlock (or click Rescan Mods) so Glamour re-uploads missing slices to the sync server."
                .into(),
        ),
    }
}

async fn probe_network_server_with_slices(
    server_url: &str,
    live_beacon: Option<&LiveBeaconInfo>,
    local_shareable_shas: &[String],
) -> DoctorCheck {
    let client = match reqwest::Client::builder().timeout(NETWORK_TIMEOUT).build() {
        Ok(c) => c,
        Err(e) => {
            return DoctorCheck {
                id: "network_server".into(),
                name: "Sync server reachability".into(),
                status: DoctorStatus::Fail,
                summary: format!("Failed to initialize HTTP client: {e}"),
                detail: Some(format!("url={server_url}")),
                hint: None,
            };
        }
    };

    let base = server_url.trim_end_matches('/');
    let primary_url = format!("{base}/health");
    let fallback_url = format!("{base}/api/health");

    let t0 = Instant::now();
    match client.get(&primary_url).send().await {
        Ok(resp) if resp.status() == reqwest::StatusCode::OK => {
            let elapsed_ms = t0.elapsed().as_millis();
            match read_bounded_body(resp, MAX_DOCTOR_HTTP_BODY_BYTES).await {
                Ok((body, _)) => match validate_glamour_server_health_json(&body) {
                    Ok(()) => {
                        finalize_healthy_server_check(
                            &client,
                            base,
                            &primary_url,
                            elapsed_ms,
                            live_beacon,
                            local_shareable_shas,
                        )
                        .await
                    }
                    Err(reason) => DoctorCheck {
                        id: "network_server".into(),
                        name: "Sync server reachability".into(),
                        status: DoctorStatus::Fail,
                        summary: format!("HTTP 200 ({elapsed_ms} ms), but {reason}"),
                        detail: Some(format!("url={primary_url}")),
                        hint: Some(
                            "Verify sync server deployment or override with --server-url <URL>."
                                .into(),
                        ),
                    },
                },
                Err(e) => DoctorCheck {
                    id: "network_server".into(),
                    name: "Sync server reachability".into(),
                    status: DoctorStatus::Fail,
                    summary: format!("Failed reading health response: {e}"),
                    detail: Some(format!("url={primary_url}")),
                    hint: Some(
                        "Verify sync server deployment or override with --server-url <URL>.".into(),
                    ),
                },
            }
        }
        Ok(resp) if resp.status() == reqwest::StatusCode::NOT_FOUND => {
            // Fall back to `/api/health` for reverse proxies or alternate API mounts.
            let t1 = Instant::now();
            match client.get(&fallback_url).send().await {
                Ok(resp2) if resp2.status() == reqwest::StatusCode::OK => {
                    let elapsed_ms = t1.elapsed().as_millis();
                    match read_bounded_body(resp2, MAX_DOCTOR_HTTP_BODY_BYTES).await {
                        Ok((body, _)) => match validate_glamour_server_health_json(&body) {
                            Ok(()) => {
                                finalize_healthy_server_check(
                                    &client,
                                    base,
                                    &fallback_url,
                                    elapsed_ms,
                                    live_beacon,
                                    local_shareable_shas,
                                )
                                .await
                            }
                            Err(reason) => DoctorCheck {
                                id: "network_server".into(),
                                name: "Sync server reachability".into(),
                                status: DoctorStatus::Fail,
                                summary: format!("HTTP 200 ({elapsed_ms} ms), but {reason}"),
                                detail: Some(format!("url={fallback_url}")),
                                hint: Some(
                                    "Verify sync server deployment or override with --server-url <URL>."
                                        .into(),
                                ),
                            },
                        },
                        Err(e) => DoctorCheck {
                            id: "network_server".into(),
                            name: "Sync server reachability".into(),
                            status: DoctorStatus::Fail,
                            summary: format!("Failed reading /api/health response: {e}"),
                            detail: Some(format!("url={fallback_url}")),
                            hint: Some(
                                "Verify sync server deployment or override with --server-url <URL>."
                                    .into(),
                            ),
                        },
                    }
                }
                Ok(resp2) => DoctorCheck {
                    id: "network_server".into(),
                    name: "Sync server reachability".into(),
                    status: DoctorStatus::Fail,
                    summary: format!(
                        "Sync server health returned HTTP {} on /health and HTTP {} on /api/health",
                        resp.status().as_u16(),
                        resp2.status().as_u16()
                    ),
                    detail: Some(format!("probed=[{primary_url}, {fallback_url}]")),
                    hint: Some(
                        "Verify sync server deployment or override with --server-url <URL>.".into(),
                    ),
                },
                Err(e) => DoctorCheck {
                    id: "network_server".into(),
                    name: "Sync server reachability".into(),
                    status: DoctorStatus::Fail,
                    summary: format!("Health probe failed on /api/health after 404 on /health: {e}"),
                    detail: Some(format!("probed=[{primary_url}, {fallback_url}]")),
                    hint: Some(
                        "Verify sync server deployment or override with --server-url <URL>.".into(),
                    ),
                },
            }
        }
        Ok(resp) => {
            let elapsed_ms = t0.elapsed().as_millis();
            DoctorCheck {
                id: "network_server".into(),
                name: "Sync server reachability".into(),
                status: DoctorStatus::Fail,
                summary: format!("HTTP {} from sync server ({elapsed_ms} ms)", resp.status()),
                detail: Some(format!("url={primary_url}")),
                hint: Some(
                    "Verify sync server deployment or override with --server-url <URL>.".into(),
                ),
            }
        }
        Err(e) => DoctorCheck {
            id: "network_server".into(),
            name: "Sync server reachability".into(),
            status: DoctorStatus::Fail,
            summary: format!("Sync server probe failed: {e}"),
            detail: Some(format!("url={primary_url}")),
            hint: Some(
                "Check internet connectivity/DNS or override with --server-url <URL>.".into(),
            ),
        },
    }
}

fn read_steam_inf_client_version(steam_inf: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(steam_inf).ok()?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim().eq_ignore_ascii_case("ClientVersion")
        {
            let v = v.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn sha256_bytes_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    to_hex(&hasher.finalize())
}

fn short_hash(h: &str) -> String {
    short_prefix(h, 12)
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= MIB {
        format!("{:.2} MiB", bytes as f64 / MIB)
    } else if bytes as f64 >= KIB {
        format!("{:.1} KiB", bytes as f64 / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn probe_dir_writable(dir: &Path) -> (bool, bool, Option<String>) {
    let exists = dir.exists();
    let target = if exists {
        if !dir.is_dir() {
            return (true, false, Some("path exists and is not a directory".into()));
        }
        dir.to_path_buf()
    } else {
        match dir.ancestors().find(|p| p.exists()) {
            Some(anc) if anc.is_dir() => anc.to_path_buf(),
            Some(_) => {
                return (
                    false,
                    false,
                    Some("parent path exists and is not a directory".into()),
                );
            }
            None => return (false, false, Some("no existing ancestor directory".into())),
        }
    };

    let seq = DOCTOR_PROBE_SEQ.fetch_add(1, Ordering::Relaxed);
    let probe_path = target.join(format!(
        ".glamour-doctor-probe-{}-{}-{seq}",
        std::process::id(),
        unix_now_secs()
    ));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe_path)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe_path);
            (exists, true, None)
        }
        Err(e) => (exists, false, Some(e.to_string())),
    }
}

fn dir_total_bytes(dir: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            total = total.saturating_add(dir_total_bytes(&entry.path()));
        } else if ft.is_file()
            && let Ok(meta) = entry.metadata()
        {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

#[cfg(target_os = "linux")]
fn find_executable_in_path(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if let Ok(meta) = std::fs::metadata(&candidate)
            && meta.is_file()
            && (meta.permissions().mode() & 0o111) != 0
        {
            return Some(candidate);
        }
    }
    None
}

#[cfg(any(target_os = "linux", test))]
fn parse_fuse_conf_user_allow_other(contents: &str) -> bool {
    contents.lines().any(|line| {
        let stripped = line.split('#').next().unwrap_or("").trim();
        stripped == "user_allow_other"
    })
}

#[cfg(any(target_os = "linux", test))]
pub fn unescape_proc_mount_path(raw: &str) -> String {
    raw.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

#[cfg(any(target_os = "linux", test))]
fn find_glamour_mounts(proc_mounts: &str, expected_mountpoint: &Path) -> Vec<(String, String)> {
    let expected_raw = expected_mountpoint.to_string_lossy().to_string();
    let leaf = expected_mountpoint
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("glamour");
    let expected_canon = expected_mountpoint
        .parent()
        .and_then(|p| std::fs::canonicalize(p).ok())
        .map(|p| p.join(leaf).to_string_lossy().to_string());

    let mut hits = Vec::new();
    for line in proc_mounts.lines() {
        let mut cols = line.split_whitespace();
        let (Some(fsname), Some(mp_escaped), Some(fstype)) =
            (cols.next(), cols.next(), cols.next())
        else {
            continue;
        };
        let mp = unescape_proc_mount_path(mp_escaped);
        let matches_fs = (fsname.eq_ignore_ascii_case("glamour")
            || fsname.eq_ignore_ascii_case("synclock"))
            && fstype.to_ascii_lowercase().starts_with("fuse");
        let matches_mp = mp == expected_raw || expected_canon.as_deref() == Some(mp.as_str());
        if matches_fs || matches_mp {
            hits.push((fsname.to_string(), mp));
        }
    }
    hits
}

#[cfg(target_os = "linux")]
fn parse_agent_cmdline_citadel(args: &[String], proc_dir: Option<&Path>) -> PathBuf {
    let mut i = 1usize;
    while i < args.len() {
        let arg = &args[i];
        if let Some(val) = arg.strip_prefix("--citadel-dir=").or_else(|| arg.strip_prefix("--citadel=")) {
            return normalize_citadel_dir(PathBuf::from(val));
        }
        if (arg == "--citadel-dir" || arg == "--citadel") && i + 1 < args.len() {
            return normalize_citadel_dir(PathBuf::from(&args[i + 1]));
        }
        i += 1;
    }
    if let Some(dir) = proc_dir
        && let Ok(env_raw) = std::fs::read(dir.join("environ"))
    {
        for entry in env_raw.split(|&b| b == 0) {
            if let Ok(s) = std::str::from_utf8(entry)
                && let Some(val) = s.strip_prefix("DEADLOCK_CITADEL_DIR=")
                && !val.trim().is_empty()
            {
                return normalize_citadel_dir(PathBuf::from(val.trim()));
            }
        }
    }
    default_citadel_dir()
}

#[cfg(target_os = "linux")]
fn is_glamour_agent_running_for(citadel_dir: &Path) -> bool {
    let target_norm = normalize_citadel_dir(citadel_dir.to_path_buf());
    let target_canon = std::fs::canonicalize(&target_norm).unwrap_or(target_norm);
    let self_pid = std::process::id();
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return false;
    };
    for entry in rd.flatten() {
        let Some(pid_str) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        if pid == self_pid {
            continue;
        }
        let Ok(raw) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let args: Vec<String> = raw
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        let Some(argv0) = args.first() else {
            continue;
        };
        let exe_name = Path::new(argv0)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if exe_name != "glamour-agent" {
            continue;
        }
        let is_oneshot = args.iter().skip(1).any(|a| {
            matches!(
                a.as_str(),
                "doctor"
                    | "--cleanup-gameinfo"
                    | "--clear-quarantine"
                    | "--no-mount"
                    | "-h"
                    | "--help"
                    | "-V"
                    | "--version"
            )
        });
        if is_oneshot {
            continue;
        }
        let proc_citadel = parse_agent_cmdline_citadel(&args, Some(&entry.path()));
        let proc_canon = std::fs::canonicalize(&proc_citadel).unwrap_or(proc_citadel);
        if proc_canon == target_canon {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone)]
struct LiveBeaconInfo {
    port: u16,
    token: String,
    mount_mode: String,
    version: String,
}

pub fn is_live_mount_mode(mode: &str) -> bool {
    matches!(mode.to_ascii_lowercase().as_str(), "fuse" | "fuse3" | "winfsp" | "webdav")
}

fn check_live_runtime_beacon(
    live_beacon: Option<&LiveBeaconInfo>,
    expected_version: &str,
) -> Option<DoctorCheck> {
    let beacon = live_beacon?;
    let is_direct = beacon.mount_mode.eq_ignore_ascii_case("direct");
    let raw_version = beacon.version.trim();
    let display_version = if raw_version.is_empty() {
        "unknown"
    } else {
        raw_version
    };
    let is_stale_version = raw_version != expected_version;
    let detail = format!(
        "port={} | live_mount_mode={} | agent_version={display_version} | expected_version={expected_version}",
        beacon.port, beacon.mount_mode
    );

    if !is_direct && !is_live_mount_mode(&beacon.mount_mode) {
        return Some(DoctorCheck {
            id: "live_runtime".into(),
            name: "Live session".into(),
            status: DoctorStatus::Warn,
            summary: "Glamour could not confirm a live mod mount for this session.".into(),
            detail: Some(detail),
            hint: Some("Restart Deadlock through Glamour and check the live session again.".into()),
        });
    }
    if is_direct && is_stale_version {
        return Some(DoctorCheck {
            id: "live_runtime".into(),
            name: "Live session".into(),
            status: DoctorStatus::Warn,
            summary: format!(
                "Live glamour-agent is running an older version (v{display_version} vs v{expected_version}) in static local-only mode; other players' mods cannot load"
            ),
            detail: Some(detail),
            hint: Some(
                "Sync Glamour's runtime files, install or repair WinFsp/FUSE3, and restart Deadlock."
                    .into(),
            ),
        });
    }
    if is_direct {
        return Some(DoctorCheck {
            id: "live_runtime".into(),
            name: "Live session".into(),
            status: DoctorStatus::Warn,
            summary: "Live glamour-agent is running in static local-only mode; other players' mods cannot load mid-match".into(),
            detail: Some(detail),
            hint: Some(
                "Install or repair WinFsp (Windows) or check FUSE3 permissions (Linux), then restart Deadlock."
                    .into(),
            ),
        });
    }
    if is_stale_version {
        return Some(DoctorCheck {
            id: "live_runtime".into(),
            name: "Live session".into(),
            status: DoctorStatus::Warn,
            summary: format!(
                "Live glamour-agent is running an older version (v{display_version} vs v{expected_version})"
            ),
            detail: Some(detail),
            hint: Some(
                "Sync Glamour's runtime files and restart Deadlock so the updated agent runs."
                    .into(),
            ),
        });
    }

    Some(DoctorCheck {
        id: "live_runtime".into(),
        name: "Live session".into(),
        status: DoctorStatus::Pass,
        summary: format!(
            "Live agent v{display_version} running ({})",
            beacon.mount_mode
        ),
        detail: Some(detail),
        hint: None,
    })
}

fn probe_local_bridge_health(addr: SocketAddr) -> bool {
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(250)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
    let req = format!(
        "GET /health HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
        addr.port()
    );
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = [0u8; 4096];
    let mut total = 0usize;
    while total < buf.len() {
        match stream.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&buf[..total]);
    let Some((head, body)) = text.split_once("\r\n\r\n") else {
        return false;
    };
    if !head.starts_with("HTTP/1.1 200") && !head.starts_with("HTTP/1.0 200") {
        return false;
    }
    serde_json::from_str::<serde_json::Value>(body.trim()).is_ok_and(|v| {
        v.get("ok").and_then(|b| b.as_bool()) == Some(true)
            && v.get("service").and_then(|s| s.as_str()) == Some("glamour-agent")
    })
}

fn runtime_beacon_path() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA")
            && !local.trim().is_empty()
        {
            return PathBuf::from(local.trim()).join("Glamour").join("runtime.json");
        }
    }
    if let Ok(xdg) = std::env::var("XDG_STATE_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg.trim()).join("glamour").join("runtime.json");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home.trim()).join(".local/state/glamour/runtime.json");
    }
    std::env::temp_dir().join("glamour-state").join("runtime.json")
}

fn read_live_beacon_for(citadel_dir: &Path) -> Option<LiveBeaconInfo> {
    let target_norm = normalize_citadel_dir(citadel_dir.to_path_buf());
    let target_canon = std::fs::canonicalize(&target_norm).unwrap_or(target_norm);

    let raw = std::fs::read_to_string(runtime_beacon_path()).ok()?;
    let val = serde_json::from_str::<serde_json::Value>(&raw).ok()?;
    let port = val
        .get("port")
        .and_then(|p| p.as_u64())
        .and_then(|p| u16::try_from(p).ok())?;
    if port == 0 {
        return None;
    }
    let citadel_matches = val
        .get("citadelDir")
        .and_then(|c| c.as_str())
        .map(|c| {
            let b_norm = normalize_citadel_dir(PathBuf::from(c));
            let b_canon = std::fs::canonicalize(&b_norm).unwrap_or(b_norm);
            b_canon == target_canon
        })
        .unwrap_or(true);
    if !citadel_matches {
        return None;
    }
    if !probe_local_bridge_health(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)) {
        return None;
    }
    Some(LiveBeaconInfo {
        port,
        token: val
            .get("token")
            .and_then(|t| t.as_str())
            .unwrap_or_default()
            .to_string(),
        mount_mode: val
            .get("mountMode")
            .and_then(|m| m.as_str())
            .unwrap_or_default()
            .to_string(),
        version: val
            .get("version")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
    })
}

#[cfg(not(target_os = "linux"))]
fn is_glamour_agent_running_for(citadel_dir: &Path) -> bool {
    if read_live_beacon_for(citadel_dir).is_some() {
        return true;
    }
    let port: u16 =
        crate::config::env_var_with_legacy("GLAMOUR_BRIDGE_PORT", "SYNCLOCK_BRIDGE_PORT")
            .and_then(|s| s.parse().ok())
            .filter(|&p| p > 0)
            .unwrap_or(38471);
    probe_local_bridge_health(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doctor_distinguishes_crash_records_from_mount_lists() {
        let dir = unique_tmp_dir("sentinel");
        let path = dir.join("active_peers.json");
        let mut warnings = Vec::new();
        let hash = "a".repeat(64);
        let record = serde_json::json!({"id":"session", "timestamp":123, "read_hashes":[hash]});
        std::fs::write(&path, record.to_string()).unwrap();
        assert!(describe_sentinel(&path, false, &mut warnings).contains("1 peer"));
        assert!(warnings[0].contains("two consecutive"));
        warnings.clear();
        std::fs::write(&path, serde_json::json!([hash]).to_string()).unwrap();
        assert!(describe_sentinel(&path, false, &mut warnings).contains("ignored"));
        assert!(describe_sentinel(&path, true, &mut warnings).contains("mounted"));
        assert!(warnings.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn unique_tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "glamour_doctor_{tag}_{}_{}",
            std::process::id(),
            unix_now_secs()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn local_mods_warns_about_quarantined_peers_and_missing_link_targets() {
        let tmp = unique_tmp_dir("quarantine");
        let opts = DoctorOptions {
            citadel_dir: tmp.join("citadel"),
            config_dir: tmp.join("config"),
            cache_dir: tmp.join("cache"),
            ..Default::default()
        };
        let library = opts.config_dir.join("library");
        std::fs::create_dir_all(&library).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(tmp.join("missing.vpk"), library.join("skin.vpk")).unwrap();
        let mut settings = GlamourSettings::default();
        settings.quarantined_hashes.insert("ab".repeat(32));
        settings.save(&opts.config_dir.join("settings.json")).unwrap();
        let loaded = read_settings_readonly(&opts.config_dir);
        let (check, _) = check_local_mods(&opts.citadel_dir, &opts, None, &loaded, false);
        assert_eq!(check.status, DoctorStatus::Warn);
        let hint = check.hint.unwrap();
        assert!(hint.contains("1 peer file after repeated crashes"));
        #[cfg(unix)]
        assert!(hint.contains("skin.vpk"));
        assert_eq!(read_settings_readonly(&opts.config_dir).settings.quarantined_hashes.len(), 1);
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn offline_doctor_against_real_local_deadlock_install() {
        let Some(citadel) = glamour_vrf::discover_deadlock_citadel_dir() else {
            return;
        };

        let tmp = unique_tmp_dir("real");
        let opts = DoctorOptions {
            citadel_dir: citadel.clone(),
            panorama_dir: None,
            config_dir: tmp.join("config"),
            cache_dir: tmp.join("cache"),
            bridge_url: None,
            server_url: None,
            check_network: false,
        };

        let report = run_doctor(&opts).await;
        println!("{}", report.format_human());

        // Verify JSON serialization round-trips cleanly.
        let json_str = report.to_json_pretty().expect("doctor JSON serialization");
        let parsed: DoctorReport =
            serde_json::from_str(&json_str).expect("doctor JSON deserialization");
        assert_eq!(parsed.ok, report.ok);
        assert_eq!(parsed.checks.len(), report.checks.len());
        assert_eq!(parsed.checks.iter().filter(|c| c.id != "live_runtime").count(), 8);

        // deadlock_install passes with 46 active heroes.
        let dl = report
            .checks
            .iter()
            .find(|c| c.id == "deadlock_install")
            .unwrap();
        assert_eq!(dl.status, DoctorStatus::Pass, "deadlock_install: {dl:?}");
        assert!(
            dl.summary.contains("46 active heroes"),
            "expected 46 heroes in summary, got: {}",
            dl.summary
        );

        // gameinfo_gi is clean.
        let gi = report
            .checks
            .iter()
            .find(|c| c.id == "gameinfo_gi")
            .unwrap();
        assert_eq!(gi.status, DoctorStatus::Pass, "gameinfo_gi: {gi:?}");

        // mount_backend runs cleanly.
        let mb = report
            .checks
            .iter()
            .find(|c| c.id == "mount_backend")
            .unwrap();
        assert_ne!(mb.status, DoctorStatus::Fail, "mount_backend: {mb:?}");

        // Network checks were skipped offline.
        let nb = report
            .checks
            .iter()
            .find(|c| c.id == "network_bridge")
            .unwrap();
        assert_eq!(nb.status, DoctorStatus::Pass);
        assert!(nb.summary.to_ascii_lowercase().contains("skipped"));

        assert!(report.ok, "expected overall report.ok == true");
        assert_eq!(report.exit_code(), 0);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn synthetic_broken_citadel_dir_fails_report() {
        let tmp = unique_tmp_dir("broken");
        let broken_citadel = tmp.join("missing_citadel");

        let opts = DoctorOptions {
            citadel_dir: broken_citadel,
            panorama_dir: Some(tmp.join("no_panorama")),
            config_dir: tmp.join("config"),
            cache_dir: tmp.join("cache"),
            bridge_url: None,
            server_url: None,
            check_network: false,
        };

        let report = run_doctor(&opts).await;
        assert!(!report.ok, "broken citadel_dir must yield ok == false");
        assert_eq!(report.exit_code(), 1);

        let dl = report
            .checks
            .iter()
            .find(|c| c.id == "deadlock_install")
            .unwrap();
        assert_eq!(dl.status, DoctorStatus::Fail);

        let gi = report
            .checks
            .iter()
            .find(|c| c.id == "gameinfo_gi")
            .unwrap();
        assert_eq!(gi.status, DoctorStatus::Fail);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn synthetic_dirty_gameinfo_warns_with_cleanup_hint() {
        let tmp = unique_tmp_dir("dirty_gi");
        let fake_citadel = tmp.join("citadel");
        std::fs::create_dir_all(&fake_citadel).unwrap();

        let dirty_gameinfo = r#""GameInfo"
{
    PGIVersion "TEST"
    FileSystem
    {
        SearchPaths
        {
            Mod                 citadel
            Write               citadel
            Game                citadel/glamour
            Game                citadel/addons
            Game                citadel
            Game                core
        }
    }
}
"#;
        std::fs::write(fake_citadel.join("gameinfo.gi"), dirty_gameinfo).unwrap();

        let gi = check_gameinfo_gi_with_agent_running(&fake_citadel, false);
        assert_eq!(gi.status, DoctorStatus::Warn, "dirty gameinfo must Warn: {gi:?}");
        let hint = gi.hint.as_deref().unwrap_or("");
        assert!(
            hint.contains("--cleanup-gameinfo"),
            "expected --cleanup-gameinfo hint, got: {hint:?}"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn manifest_patch_drift_triggers_rebase_stock_warning() {
        let Some(citadel) = glamour_vrf::discover_deadlock_citadel_dir() else {
            return;
        };
        let tmp = unique_tmp_dir("drift");
        let manifest_path = tmp.join("manifest.json");
        std::fs::write(
            &manifest_path,
            serde_json::json!({
                "version": "0.1.0",
                "clientVersion": "6899",
                "stock_popup_esc_menu_sha256": "0000000000000000000000000000000000000000000000000000000000000000"
            })
            .to_string(),
        )
        .unwrap();

        let (check, _) = check_deadlock_install(&citadel, Some(&manifest_path));
        assert_eq!(check.status, DoctorStatus::Warn, "drift must Warn: {check:?}");
        let hint = check.hint.as_deref().unwrap_or("");
        assert!(
            hint.contains("npm run rebase-stock"),
            "expected rebase-stock hint, got: {hint:?}"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn fuse_conf_and_proc_mounts_parsers_handle_edge_cases() {
        assert!(!parse_fuse_conf_user_allow_other("#user_allow_other\n"));
        assert!(parse_fuse_conf_user_allow_other("  user_allow_other  # ok\n"));

        let mounts = "\
tmpfs /tmp tmpfs rw 0 0
glamour /mnt/games/Steam\\040Library/Deadlock/game/citadel/glamour fuse.glamour ro,nosuid 0 0
";
        let hits = find_glamour_mounts(
            mounts,
            Path::new("/mnt/games/Steam Library/Deadlock/game/citadel/glamour"),
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, "glamour");
        assert_eq!(
            hits[0].1,
            "/mnt/games/Steam Library/Deadlock/game/citadel/glamour"
        );
    }

    #[test]
    fn windows_dev_mode_parser_strictly_checks_dword_value() {
        let on = "HKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\AppModelUnlock\r\n    AllowDevelopmentWithoutDevLicense    REG_DWORD    0x1\r\n";
        let off = "    AllowDevelopmentWithoutDevLicense    REG_DWORD    0x0\r\n";
        let hex_16 = "    AllowDevelopmentWithoutDevLicense    REG_DWORD    0x10\r\n";
        let hex_17 = "    AllowDevelopmentWithoutDevLicense    REG_DWORD    0x11\r\n";
        assert_eq!(parse_windows_dev_mode_reg_output(on), Some(true));
        assert_eq!(parse_windows_dev_mode_reg_output(off), Some(false));
        assert_eq!(parse_windows_dev_mode_reg_output(hex_16), Some(false));
        assert_eq!(parse_windows_dev_mode_reg_output(hex_17), Some(false));
        assert_eq!(parse_windows_dev_mode_reg_output("unrelated output"), None);
    }

    #[test]
    fn steam_library_vdf_parser_ignores_apps_section_numeric_ids() {
        let vdf = r#"
"libraryfolders"
{
    "0"
    {
        "path"      "/mnt/games/SteamLibrary"
        "label"     ""
        "apps"
        {
            "1422450"   "41234567890"
            "730"       "50000000"
        }
    }
    "1"
    {
        "path"      "D:\\SteamLib"
        "apps"
        {
            "1422450"   "1"
        }
    }
}
"#;
        let paths = parse_steam_library_vdf_text(vdf);
        assert_eq!(paths.len(), 2, "must ignore numeric app IDs inside apps block: {paths:?}");
        assert!(paths[0].to_string_lossy().contains("/mnt/games/SteamLibrary"));
        assert!(paths[1].to_string_lossy().contains("SteamLib"));
    }

    #[test]
    fn empty_panorama_dist_dir_is_not_treated_as_valid_files_dir() {
        let tmp = unique_tmp_dir("empty_pano");
        let dist = tmp.join("panorama/dist");
        let files = dist.join("files");
        std::fs::create_dir_all(&files).unwrap();

        let empty_found = inspect_panorama_candidate(&dist);
        assert!(
            empty_found.files_dir.is_none(),
            "empty panorama/dist/files must not match"
        );

        std::fs::create_dir_all(files.join("panorama/scripts")).unwrap();
        std::fs::write(files.join("panorama/scripts/glamour.vjs_c"), b"stub").unwrap();
        let populated = inspect_panorama_candidate(&dist);
        assert_eq!(populated.files_dir.as_deref(), Some(files.as_path()));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn doctor_stays_strictly_readonly_on_missing_cache_dir_and_probes_health() {
        let tmp = unique_tmp_dir("readonly_cache");
        let missing_cache = tmp.join("uncreated_cache");
        let opts = DoctorOptions {
            citadel_dir: glamour_vrf::discover_deadlock_citadel_dir()
                .unwrap_or_else(|| tmp.join("no_citadel")),
            panorama_dir: None,
            config_dir: tmp.join("cfg"),
            cache_dir: missing_cache.clone(),
            bridge_url: None,
            server_url: None,
            check_network: false,
        };
        let _report = run_doctor(&opts).await;
        assert!(
            !missing_cache.exists(),
            "doctor must never create cache_dir or write scan_cache.json"
        );

        // Verify loopback bridge health probe & bounded network probes.
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req_buf = [0u8; 512];
                let _ = stream.read(&mut req_buf);
                let body = r#"{"ok":true,"service":"glamour-agent"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        assert!(probe_local_bridge_health(addr));
        let _ = srv.join();

        // Verify network probes reject spoofed 200 OK without markers & cap >64 KiB bodies.
        let app = axum::Router::new()
            .route("/bad-bridge", axum::routing::get(|| async { "<html>hello glamour</html>" }))
            .route(
                "/good-bridge",
                axum::routing::get(|| async { "<title>GLAMOUR_READY</title>" }),
            )
            .route(
                "/bad-health/health",
                axum::routing::get(|| async { r#"{"ok":true,"service":"not-glamour"}"# }),
            )
            .route(
                "/good-health/health",
                axum::routing::get(|| async { r#"{"ok":true,"service":"glamour-server"}"# }),
            )
            .route(
                "/huge-bridge",
                axum::routing::get(|| async { "A".repeat(128 * 1024) }),
            );
        let ax_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let ax_addr = ax_listener.local_addr().unwrap();
        let ax_handle = tokio::spawn(async move {
            let _ = axum::serve(ax_listener, app).await;
        });

        let bad_b = probe_network_bridge(&format!("http://{ax_addr}/bad-bridge")).await;
        assert_eq!(bad_b.status, DoctorStatus::Fail);
        let good_b = probe_network_bridge(&format!("http://{ax_addr}/good-bridge")).await;
        assert_eq!(good_b.status, DoctorStatus::Pass);
        let huge_b = probe_network_bridge(&format!("http://{ax_addr}/huge-bridge")).await;
        assert_eq!(huge_b.status, DoctorStatus::Fail);
        assert!(
            huge_b.detail.as_deref().unwrap_or("").contains("65536"),
            "huge bridge response must be capped at 64 KiB: {:?}",
            huge_b.detail
        );

        let bad_s = probe_network_server(&format!("http://{ax_addr}/bad-health")).await;
        assert_eq!(bad_s.status, DoctorStatus::Fail);
        let good_s = probe_network_server(&format!("http://{ax_addr}/good-health")).await;
        assert_eq!(good_s.status, DoctorStatus::Pass);

        ax_handle.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn network_server_probe_verifies_published_slice_head_availability() {
        let present_sha = "a".repeat(64);
        let missing_sha = "b".repeat(64);
        let present_for_srv = present_sha.clone();

        let srv_app = axum::Router::new()
            .route(
                "/health",
                axum::routing::get(|| async { r#"{"ok":true,"service":"glamour-server"}"# }),
            )
            .route(
                "/v1/slices/{sha}",
                axum::routing::head(move |axum::extract::Path(sha): axum::extract::Path<String>| {
                    let ok_sha = present_for_srv.clone();
                    async move {
                        if sha == ok_sha {
                            axum::http::StatusCode::OK
                        } else {
                            axum::http::StatusCode::NOT_FOUND
                        }
                    }
                }),
            );
        let srv_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let srv_addr = srv_listener.local_addr().unwrap();
        let srv_task = tokio::spawn(async move {
            let _ = axum::serve(srv_listener, srv_app).await;
        });

        let ok_sha_bridge = present_sha.clone();
        let miss_sha_bridge = missing_sha.clone();
        let bridge_app = axum::Router::new().route(
            "/api/published",
            axum::routing::get(
                move |axum::extract::Query(q): axum::extract::Query<BTreeMap<String, String>>| {
                    let ok_s = ok_sha_bridge.clone();
                    let miss_s = miss_sha_bridge.clone();
                    async move {
                        if q.get("token").map(String::as_str) == Some("tok_ok") {
                            axum::Json(serde_json::json!({
                                "slices": [{ "source": "r2", "sliceSha256": ok_s }]
                            }))
                        } else {
                            axum::Json(serde_json::json!({
                                "slices": [
                                    { "source": "r2", "sliceSha256": ok_s },
                                    { "source": "r2", "sliceSha256": miss_s }
                                ]
                            }))
                        }
                    }
                },
            ),
        );
        let bridge_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let bridge_addr = bridge_listener.local_addr().unwrap();
        let bridge_task = tokio::spawn(async move {
            let _ = axum::serve(bridge_listener, bridge_app).await;
        });

        // 1. All published slices return 200 on HEAD -> Pass!
        let ok_beacon = LiveBeaconInfo {
            port: bridge_addr.port(),
            token: "tok_ok".into(),
            mount_mode: "fuse".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        };
        let pass_check = probe_network_server_with_slices(
            &format!("http://{srv_addr}"),
            Some(&ok_beacon),
            &[],
        )
        .await;
        assert_eq!(pass_check.status, DoctorStatus::Pass);
        assert!(pass_check.summary.contains("1/1 published slice(s) verified"));

        // 2. Missing R2 slice returns 404 on HEAD -> honest Warn (never fake green Pass!)
        let warn_beacon = LiveBeaconInfo {
            port: bridge_addr.port(),
            token: "tok_missing".into(),
            mount_mode: "fuse".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        };
        let warn_check = probe_network_server_with_slices(
            &format!("http://{srv_addr}"),
            Some(&warn_beacon),
            &[],
        )
        .await;
        assert_eq!(warn_check.status, DoctorStatus::Warn);
        assert!(warn_check.summary.contains("1/2 published mod slice(s) failed"));
        assert!(
            warn_check
                .detail
                .as_deref()
                .unwrap_or("")
                .contains("HTTP 404")
        );

        bridge_task.abort();
        srv_task.abort();
    }

    #[test]
    fn doctor_live_beacon_check_warns_on_stale_version_and_direct_mode() {
        let stale = LiveBeaconInfo {
            port: 38471,
            token: "tok".into(),
            mount_mode: "winfsp".into(),
            version: "0.2.7".into(),
        };
        let c_stale = check_live_runtime_beacon(Some(&stale), "0.2.8").unwrap();
        assert_eq!(c_stale.status, DoctorStatus::Warn);
        assert!(c_stale.summary.contains("0.2.7") && c_stale.summary.contains("0.2.8"));

        let direct = LiveBeaconInfo {
            port: 38471,
            token: "tok".into(),
            mount_mode: "direct".into(),
            version: "0.2.8".into(),
        };
        let c_direct = check_live_runtime_beacon(Some(&direct), "0.2.8").unwrap();
        assert_eq!(c_direct.status, DoctorStatus::Warn);
        assert!(c_direct.summary.contains("static local-only mode"));

        let empty_ver = LiveBeaconInfo {
            port: 38471,
            token: "tok".into(),
            mount_mode: "fuse".into(),
            version: String::new(),
        };
        let c_empty = check_live_runtime_beacon(Some(&empty_ver), "0.2.8").unwrap();
        assert_eq!(c_empty.status, DoctorStatus::Warn);
        assert!(c_empty.summary.contains("unknown"));

        let ok = LiveBeaconInfo {
            port: 38471,
            token: "tok".into(),
            mount_mode: "fuse".into(),
            version: "0.2.8".into(),
        };
        let c_ok = check_live_runtime_beacon(Some(&ok), "0.2.8").unwrap();
        assert_eq!(c_ok.status, DoctorStatus::Pass);
        assert!(check_live_runtime_beacon(None, "0.2.8").is_none());
    }

    #[test]
    fn extract_r2_slice_hashes_includes_decoupled_audio_layer_slices() {
        let skin_sha = "1".repeat(64);
        let audio_sha = "2".repeat(64);
        let primary_r2 = "3".repeat(64);
        let payload = serde_json::json!({
            "slices": [
                {
                    "source": "gamebanana",
                    "sliceSha256": skin_sha,
                    "downloadUrl": "https://files.gamebanana.com/mods/skin.vpk",
                    "audioLayer": {
                        "source": "r2",
                        "sliceSha256": audio_sha.to_ascii_uppercase(),
                        "downloadUrl": format!("/v1/slices/{audio_sha}")
                    }
                },
                {
                    "source": "r2",
                    "sliceSha256": primary_r2,
                    "downloadUrl": format!("/v1/slices/{primary_r2}")
                }
            ]
        });
        let hashes = extract_r2_slice_hashes_from_published(&payload);
        assert_eq!(hashes, vec![audio_sha.clone(), primary_r2]);

        let mut broad: Vec<_> = (10..30).map(|n| serde_json::json!({
            "source": "r2", "sliceSha256": format!("{n:064x}")
        })).collect();
        broad.push(payload["slices"][0].clone());
        let sample = extract_r2_slice_hashes_from_published(&serde_json::json!({"slices": broad}));
        assert_eq!(sample.len(), 16);
        assert_eq!(sample[0], audio_sha);
    }
}
