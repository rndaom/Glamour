//! Unified desktop health diagnostics (combining `glamour-agent doctor` with Steam & bundle
//! checks), redacted support report generation, and safe 1-click remediations.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use glamour_agent::config::{GlamourSettings, default_cache_dir, default_config_dir};
use glamour_agent::doctor::{DoctorCheck, DoctorOptions, DoctorStatus, run_doctor};
use glamour_agent::identity::unix_now_secs;

use crate::branding::{
    APP_NAME, APP_VERSION, agent_binary_filename, canonical_runtime_prefix,
    expected_launcher_path, non_empty_env,
};
use crate::installer_sync::{
    InstalledBundleMeta, SetupRequest, SetupStatus, discover_bundled_resources,
    setup_steam_one_click, sync_runtime_prefix,
};
use crate::mod_overview::clear_all_quarantined;
use crate::runtime_status::redact_log_line;
use crate::steam_vdf::{
    SteamDiscovery, detect_chained_wrappers, discover_steam_with_root,
    launcher_matches_expected, resolve_existing_citadel_dir,
};
use crate::{Error, Result};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthCheckOptions {
    pub check_network: bool,
    pub steam_root: Option<PathBuf>,
    pub citadel_dir: Option<PathBuf>,
    pub config_dir: Option<PathBuf>,
    pub cache_dir: Option<PathBuf>,
    pub prefix: Option<PathBuf>,
    pub panorama_dir: Option<PathBuf>,
    pub server_url: Option<String>,
    pub bridge_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthCheckItem {
    pub id: String,
    pub name: String,
    pub status: DoctorStatus,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix_action: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HealthSummaryCounts {
    pub pass: usize,
    pub warn: usize,
    pub fail: usize,
    pub total: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthCheckReport {
    pub ok: bool,
    pub app_version: String,
    pub platform: String,
    pub generated_at_epoch_s: u64,
    pub summary: HealthSummaryCounts,
    pub checks: Vec<HealthCheckItem>,
    pub redacted_text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemediationOptions {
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemediationResult {
    pub action_id: String,
    pub ok: bool,
    pub needs_steam_restart: bool,
    pub message: String,
}

/// Runs `glamour-agent doctor` plus desktop Steam/bundle checks and formats a redacted report.
pub async fn run_health_check(opts: HealthCheckOptions) -> HealthCheckReport {
    let prefix = opts.prefix.unwrap_or_else(canonical_runtime_prefix);
    let config_dir = opts.config_dir.unwrap_or_else(default_config_dir);
    let cache_dir = opts.cache_dir.unwrap_or_else(default_cache_dir);

    let steam = discover_steam_with_root(
        opts.steam_root.as_deref(),
        Some(&prefix),
        opts.citadel_dir.as_deref(),
    );

    let mut doctor_opts = DoctorOptions {
        config_dir: config_dir.clone(),
        cache_dir: cache_dir.clone(),
        panorama_dir: opts.panorama_dir.clone().or_else(|| {
            let installed_pan = prefix.join("panorama").join("dist").join("files");
            installed_pan.is_dir().then_some(installed_pan)
        }),
        bridge_url: opts.bridge_url.clone(),
        server_url: opts.server_url.clone(),
        check_network: opts.check_network,
        ..DoctorOptions::default()
    };
    if let Some(citadel) = opts
        .citadel_dir
        .clone()
        .or_else(|| steam.deadlock_citadel_dir.clone())
    {
        doctor_opts.citadel_dir = citadel;
    }

    let doctor = run_doctor(&doctor_opts).await;
    let settings = GlamourSettings::load_or_default(&config_dir.join("settings.json"));
    let has_quarantine = !settings.quarantined_hashes.is_empty();

    let mut checks: Vec<HealthCheckItem> = doctor
        .checks
        .into_iter()
        .map(|c| map_doctor_check(c, has_quarantine))
        .collect();

    checks.push(check_steam_install(&steam));
    checks.push(check_steam_launch_options(&steam));
    checks.push(check_runtime_bundle(&prefix));

    let mut summary = HealthSummaryCounts::default();
    for check in &checks {
        match check.status {
            DoctorStatus::Pass => summary.pass += 1,
            DoctorStatus::Warn => summary.warn += 1,
            DoctorStatus::Fail => summary.fail += 1,
        }
    }
    summary.total = checks.len();

    let ok = summary.fail == 0;
    let generated_at_epoch_s = unix_now_secs();
    let platform = doctor.platform;
    let redacted_text = format_redacted_report(&platform, &checks, summary, ok);

    HealthCheckReport {
        ok,
        app_version: APP_VERSION.to_string(),
        platform,
        generated_at_epoch_s,
        summary,
        checks,
        redacted_text,
    }
}

fn map_doctor_check(check: DoctorCheck, has_quarantine: bool) -> HealthCheckItem {
    let fix_action = match (check.id.as_str(), check.status) {
        ("gameinfo_gi", DoctorStatus::Warn | DoctorStatus::Fail) => {
            Some("repair_gameinfo".to_string())
        }
        ("local_mods", _) if has_quarantine => Some("clear_quarantine".to_string()),
        ("panorama_ui", DoctorStatus::Warn | DoctorStatus::Fail) => Some("sync_bundle".to_string()),
        _ => None,
    };

    HealthCheckItem {
        id: check.id,
        name: check.name,
        status: check.status,
        summary: check.summary,
        detail: check.detail,
        hint: check.hint,
        fix_action,
    }
}

fn check_steam_install(steam: &SteamDiscovery) -> HealthCheckItem {
    match &steam.steam_root {
        Some(root) => {
            let count = steam.accounts.len();
            let state = if steam.steam_running {
                "running"
            } else {
                "not running"
            };
            HealthCheckItem {
                id: "steam_install".into(),
                name: "Steam installation".into(),
                status: if count > 0 {
                    DoctorStatus::Pass
                } else {
                    DoctorStatus::Warn
                },
                summary: if count > 0 {
                    format!("Steam found with {count} local account(s) ({state})")
                } else {
                    format!("Steam found at {}, but no userdata accounts detected", root.display())
                },
                detail: Some(format!("root={} | accounts={count} | state={state}", root.display())),
                hint: if count == 0 {
                    Some("Sign into Steam at least once so userdata/localconfig.vdf is created.".into())
                } else {
                    None
                },
                fix_action: None,
            }
        }
        None => HealthCheckItem {
            id: "steam_install".into(),
            name: "Steam installation".into(),
            status: DoctorStatus::Fail,
            summary: "Steam installation directory was not found".into(),
            detail: None,
            hint: Some(
                "Install Steam or set STEAM_ROOT; you can still copy Launch Options manually."
                    .into(),
            ),
            fix_action: None,
        },
    }
}

fn check_steam_launch_options(steam: &SteamDiscovery) -> HealthCheckItem {
    if steam.accounts.is_empty() {
        return HealthCheckItem {
            id: "steam_launch_options".into(),
            name: "Steam Launch Options".into(),
            status: DoctorStatus::Warn,
            summary: "No Steam account config found to verify Launch Options".into(),
            detail: Some(format!("expected={}", steam.recommended_launch_options)),
            hint: Some("Paste the recommended Launch Options into Deadlock -> Properties in Steam.".into()),
            fix_action: Some("setup_steam".into()),
        };
    }

    let mut exact_count = 0usize;
    let mut stale_path_count = 0usize;
    let mut unconfigured_count = 0usize;
    let mut chained_all: Vec<String> = Vec::new();

    for acct in &steam.accounts {
        for w in detect_chained_wrappers(&acct.current_launch_options) {
            if !chained_all.contains(&w) {
                chained_all.push(w);
            }
        }
        if acct.glamour_configured {
            if !acct.launcher_needs_update
                && launcher_matches_expected(
                    &acct.current_launch_options,
                    &steam.expected_launcher_path,
                )
            {
                exact_count += 1;
            } else {
                stale_path_count += 1;
            }
        } else {
            unconfigured_count += 1;
        }
    }

    let mut detail_parts = vec![
        format!("configured={exact_count}/{}", steam.accounts.len()),
        format!("expected_launcher={}", steam.expected_launcher_path.display()),
    ];
    if stale_path_count > 0 {
        detail_parts.push(format!("needs_update={stale_path_count}"));
    }
    if !chained_all.is_empty() {
        detail_parts.push(format!("chained=[{}]", chained_all.join(", ")));
    }

    if exact_count > 0 && stale_path_count == 0 && unconfigured_count == 0 {
        HealthCheckItem {
            id: "steam_launch_options".into(),
            name: "Steam Launch Options".into(),
            status: DoctorStatus::Pass,
            summary: if chained_all.is_empty() {
                format!(
                    "Configured for all {} Steam account(s)",
                    steam.accounts.len()
                )
            } else {
                format!(
                    "Configured for all {} account(s) (chained with {})",
                    steam.accounts.len(),
                    chained_all.join(", ")
                )
            },
            detail: Some(detail_parts.join(" | ")),
            hint: None,
            fix_action: None,
        }
    } else if stale_path_count > 0 {
        HealthCheckItem {
            id: "steam_launch_options".into(),
            name: "Steam Launch Options".into(),
            status: DoctorStatus::Warn,
            summary: format!(
                "Needs update: {stale_path_count} account(s) point to an older or non-canonical launcher path"
            ),
            detail: Some(detail_parts.join(" | ")),
            hint: Some("Run 1-click Steam Setup to update Launch Options cleanly.".into()),
            fix_action: Some("setup_steam".into()),
        }
    } else if exact_count > 0 {
        HealthCheckItem {
            id: "steam_launch_options".into(),
            name: "Steam Launch Options".into(),
            status: DoctorStatus::Pass,
            summary: format!(
                "Configured for {exact_count} of {} Steam account(s)",
                steam.accounts.len()
            ),
            detail: Some(detail_parts.join(" | ")),
            hint: Some(
                "Run Steam Setup again if you also want Glamour enabled on your other Steam accounts."
                    .into(),
            ),
            fix_action: None,
        }
    } else {
        HealthCheckItem {
            id: "steam_launch_options".into(),
            name: "Steam Launch Options".into(),
            status: DoctorStatus::Warn,
            summary: "Glamour is not yet enabled in Deadlock's Steam Launch Options".into(),
            detail: Some(detail_parts.join(" | ")),
            hint: Some("Click Enable in Steam to configure Deadlock automatically.".into()),
            fix_action: Some("setup_steam".into()),
        }
    }
}

fn check_runtime_bundle(prefix: &Path) -> HealthCheckItem {
    let agent_path = prefix.join(agent_binary_filename());
    let launcher_path = expected_launcher_path(prefix);
    let panorama_dir = prefix.join("panorama").join("dist").join("files");
    let meta_path = prefix.join("glamour-bundle.json");

    let agent_ok = agent_path.is_file();
    let launcher_ok = launcher_path.is_file();
    let panorama_ok = panorama_dir.is_dir();

    let installed_version = std::fs::read_to_string(&meta_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<InstalledBundleMeta>(&raw).ok())
        .map(|m| m.version);

    let detail = format!(
        "prefix={} | agent={} | launcher={} | panorama={} | installed_version={} | app_version={APP_VERSION}",
        prefix.display(),
        if agent_ok { "present" } else { "missing" },
        if launcher_ok { "present" } else { "missing" },
        if panorama_ok { "present" } else { "missing" },
        installed_version.as_deref().unwrap_or("unknown"),
    );

    if !agent_ok || !launcher_ok || !panorama_ok {
        return HealthCheckItem {
            id: "runtime_bundle".into(),
            name: "Glamour runtime bundle".into(),
            status: DoctorStatus::Warn,
            summary: "Runtime bundle is not yet installed or is missing files".into(),
            detail: Some(detail),
            hint: Some("Run Sync Runtime Bundle to install glamour-agent, Panorama UI, and Steam launchers.".into()),
            fix_action: Some("sync_bundle".into()),
        };
    }

    if let Some(ref ver) = installed_version
        && ver != APP_VERSION
    {
        return HealthCheckItem {
            id: "runtime_bundle".into(),
            name: "Glamour runtime bundle".into(),
            status: DoctorStatus::Warn,
            summary: format!(
                "Installed runtime ({ver}) differs from {APP_NAME} ({APP_VERSION})"
            ),
            detail: Some(detail),
            hint: Some("Run Sync Runtime Bundle to update the installed runtime files.".into()),
            fix_action: Some("sync_bundle".into()),
        };
    }

    #[cfg(target_os = "windows")]
    if let Ok(ps1_raw) = std::fs::read_to_string(prefix.join("glamour-launch.ps1"))
        && ps1_has_verbatim_prefix(&ps1_raw)
    {
        return HealthCheckItem {
            id: "runtime_bundle".into(),
            name: "Glamour runtime bundle".into(),
            status: DoctorStatus::Warn,
            summary: "Installed Windows launcher contains an invalid \\\\?\\ path prefix".into(),
            detail: Some(detail),
            hint: Some("Run Sync Runtime Bundle (or Setup with Steam) to rewrite clean paths.".into()),
            fix_action: Some("sync_bundle".into()),
        };
    }

    HealthCheckItem {
        id: "runtime_bundle".into(),
        name: "Glamour runtime bundle".into(),
        status: DoctorStatus::Pass,
        summary: format!(
            "Installed and up to date ({})",
            installed_version.as_deref().unwrap_or(APP_VERSION)
        ),
        detail: Some(detail),
        hint: None,
        fix_action: None,
    }
}

/// Returns `true` if a stamped `glamour-launch.ps1` contains a Windows verbatim `\\?\` prefix
/// in any `$Installed*` assignment.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub fn ps1_has_verbatim_prefix(raw: &str) -> bool {
    raw.lines().any(|line| {
        let trimmed = line.trim_start();
        trimmed.starts_with("$Installed") && trimmed.contains(r"\\?\")
    })
}

/// Executes a safe 1-click remediation action advertised in [`HealthCheckItem::fix_action`].
pub fn run_remediation(action_id: &str, opts: RemediationOptions) -> Result<RemediationResult> {
    match action_id {
        "setup_steam" => {
            let res = setup_steam_one_click(SetupRequest {
                resource_dir: opts.resource_dir,
                steam_root: opts.steam_root,
                prefix: opts.prefix,
                citadel_dir: opts.citadel_dir,
                config_dir: opts.config_dir,
                server_url: opts.server_url,
                bridge_url: opts.bridge_url,
                account_ids: opts.account_ids,
                auto_restart_steam: opts.auto_restart_steam,
                relaunch_steam_after_patch: true,
            })?;
            Ok(RemediationResult {
                action_id: action_id.to_string(),
                ok: res.status == SetupStatus::Configured,
                needs_steam_restart: res.status == SetupStatus::SteamRunning,
                message: res.message,
            })
        }
        "sync_bundle" => {
            let bundle = discover_bundled_resources(opts.resource_dir.as_deref())?;
            let prefix = opts.prefix.unwrap_or_else(canonical_runtime_prefix);
            let config_dir = opts.config_dir.unwrap_or_else(default_config_dir);
            let citadel = resolve_existing_citadel_dir(opts.citadel_dir.as_deref(), None);
            let sync = sync_runtime_prefix(
                &bundle,
                &prefix,
                citadel.as_deref(),
                &config_dir,
                opts.server_url.as_deref(),
                opts.bridge_url.as_deref(),
            )?;
            Ok(RemediationResult {
                action_id: action_id.to_string(),
                ok: true,
                needs_steam_restart: false,
                message: format!(
                    "Synced {} runtime file(s) (v{}) to {}.",
                    sync.files_copied,
                    sync.installed_version,
                    sync.prefix.display()
                ),
            })
        }
        "repair_gameinfo" => {
            let citadel = resolve_existing_citadel_dir(opts.citadel_dir.as_deref(), None)
                .ok_or_else(|| {
                    Error::InvalidInput(
                        "Deadlock game/citadel directory not found; cannot repair gameinfo.gi."
                            .into(),
                    )
                })?;
            let recovered = glamour_vfs::gameinfo::recover_gameinfo_from_backup(&citadel)?;
            let removed = glamour_vfs::gameinfo::remove_glamour_search_path(&citadel)?;
            let msg = match (recovered, removed) {
                (true, true) => "Recovered gameinfo.gi from backup and removed stale citadel/glamour entry.".into(),
                (true, false) => "Recovered gameinfo.gi from backup.".into(),
                (false, true) => "Removed stale citadel/glamour entry from gameinfo.gi.".into(),
                (false, false) => "gameinfo.gi is already clean.".into(),
            };
            Ok(RemediationResult {
                action_id: action_id.to_string(),
                ok: true,
                needs_steam_restart: false,
                message: msg,
            })
        }
        "clear_quarantine" => {
            let config_dir = opts.config_dir.unwrap_or_else(default_config_dir);
            let cleared = clear_all_quarantined(&config_dir)?;
            Ok(RemediationResult {
                action_id: action_id.to_string(),
                ok: true,
                needs_steam_restart: false,
                message: format!("Cleared {cleared} auto-quarantined peer hash(es)."),
            })
        }
        other => Err(Error::InvalidInput(format!(
            "Unknown remediation action: '{other}'"
        ))),
    }
}

fn format_redacted_report(
    platform: &str,
    checks: &[HealthCheckItem],
    summary: HealthSummaryCounts,
    ok: bool,
) -> String {
    let mut raw = String::new();
    let _ = writeln!(raw, "{APP_NAME} Diagnostics v{APP_VERSION} ({platform})");
    raw.push('\n');
    for check in checks {
        let _ = writeln!(
            raw,
            "{} {:<20} {}",
            check.status.tag(),
            check.id,
            check.name
        );
        let _ = writeln!(raw, "       {}", check.summary);
        if let Some(ref detail) = check.detail {
            let _ = writeln!(raw, "       detail: {detail}");
        }
        if let Some(ref hint) = check.hint {
            let _ = writeln!(raw, "       hint:   {hint}");
        }
    }
    raw.push('\n');
    let verdict = if ok { "OK" } else { "FAILED" };
    let _ = writeln!(
        raw,
        "Result: {verdict} ({} passed, {} warnings, {} failed)",
        summary.pass, summary.warn, summary.fail
    );

    redact_sensitive_paths(&redact_log_line(&raw))
}

pub(crate) fn redact_sensitive_paths(input: &str) -> String {
    let mut out = input.to_string();
    for env_key in ["HOME", "USERPROFILE"] {
        if let Some(home) = non_empty_env(env_key) {
            let home_trimmed = home.trim_end_matches(['/', '\\']);
            if home_trimmed.len() >= 3 {
                out = out.replace(home_trimmed, "~");
                let slash = home_trimmed.replace('\\', "/");
                if slash != home_trimmed {
                    out = out.replace(&slash, "~");
                }
            }
        }
    }
    out
}
