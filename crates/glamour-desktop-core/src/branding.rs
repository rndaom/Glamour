//! Single source of truth for Glamour branding, endpoints, and canonical runtime paths.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const APP_NAME: &str = "Glamour";
pub const APP_IDENTIFIER: &str = "com.rndaom.glamour";
pub const DEADLOCK_APP_ID: &str = "1422450";

/// GitHub repository owner for releases and policy links.
pub const GITHUB_OWNER: &str = "rndaom";
/// GitHub repository name.
pub const GITHUB_REPO: &str = "glamour";

pub const SIGNPATH_POLICY_URL: &str =
    "https://github.com/rndaom/glamour/blob/main/CODE_SIGNING_POLICY.md";

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Summary of branding and canonical filesystem locations exposed to the desktop frontend.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrandingInfo {
    pub app_name: String,
    pub app_identifier: String,
    pub app_version: String,
    pub deadlock_app_id: String,
    pub github_owner: String,
    pub github_repo: String,
    pub signpath_policy_url: String,
    pub runtime_prefix: String,
    pub runtime_state_dir: String,
    pub config_dir: String,
    pub cache_dir: String,
    pub agent_log_path: String,
}

pub fn branding_info() -> BrandingInfo {
    BrandingInfo {
        app_name: APP_NAME.to_string(),
        app_identifier: APP_IDENTIFIER.to_string(),
        app_version: APP_VERSION.to_string(),
        deadlock_app_id: DEADLOCK_APP_ID.to_string(),
        github_owner: GITHUB_OWNER.to_string(),
        github_repo: GITHUB_REPO.to_string(),
        signpath_policy_url: SIGNPATH_POLICY_URL.to_string(),
        runtime_prefix: canonical_runtime_prefix().to_string_lossy().into_owned(),
        runtime_state_dir: runtime_state_dir().to_string_lossy().into_owned(),
        config_dir: glamour_agent::config::default_config_dir()
            .to_string_lossy()
            .into_owned(),
        cache_dir: glamour_agent::config::default_cache_dir()
            .to_string_lossy()
            .into_owned(),
        agent_log_path: agent_log_path().to_string_lossy().into_owned(),
    }
}

pub(crate) fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Canonical runtime install prefix (`~/.local/share/glamour` on Linux/Unix,
/// `%LOCALAPPDATA%\Glamour` on Windows) maintaining 100% compatibility with
/// `glamour-agent` and Steam launchers.
pub fn canonical_runtime_prefix() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = non_empty_env("LOCALAPPDATA") {
            return PathBuf::from(local).join("Glamour");
        }
        if let Some(xdg) = non_empty_env("XDG_DATA_HOME") {
            return PathBuf::from(xdg).join("glamour");
        }
        if let Some(home) = non_empty_env("HOME") {
            return PathBuf::from(home).join(".local/share/glamour");
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(xdg) = non_empty_env("XDG_DATA_HOME") {
            return PathBuf::from(xdg).join("glamour");
        }
        if let Some(home) = non_empty_env("HOME") {
            return PathBuf::from(home).join(".local/share/glamour");
        }
        if let Some(local) = non_empty_env("LOCALAPPDATA") {
            return PathBuf::from(local).join("Glamour");
        }
    }
    PathBuf::from(".glamour-runtime")
}

/// Runtime state directory (`$XDG_STATE_HOME/glamour` or `~/.local/state/glamour` on Linux/Unix;
/// `%LOCALAPPDATA%\Glamour` on Windows).
pub fn runtime_state_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = non_empty_env("LOCALAPPDATA") {
            return PathBuf::from(local).join("Glamour");
        }
        if let Some(xdg) = non_empty_env("XDG_STATE_HOME") {
            return PathBuf::from(xdg).join("glamour");
        }
        if let Some(home) = non_empty_env("HOME") {
            return PathBuf::from(home).join(".local/state/glamour");
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(xdg) = non_empty_env("XDG_STATE_HOME") {
            return PathBuf::from(xdg).join("glamour");
        }
        if let Some(home) = non_empty_env("HOME") {
            return PathBuf::from(home).join(".local/state/glamour");
        }
        if let Some(local) = non_empty_env("LOCALAPPDATA") {
            return PathBuf::from(local).join("Glamour");
        }
    }
    std::env::temp_dir().join("glamour-state")
}

/// Live runtime beacon written by `glamour-agent` while running.
pub fn runtime_beacon_path() -> PathBuf {
    runtime_state_dir().join("runtime.json")
}

/// Path to the `glamour-agent` stderr log produced by Steam launchers.
pub fn agent_log_path() -> PathBuf {
    runtime_state_dir().join("glamour-agent.log")
}

/// Canonical filename of the Steam Launch Options wrapper script for the current OS.
pub fn launcher_filename() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "glamour-launch.cmd"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "glamour-launch.sh"
    }
}

/// Canonical filename of the `glamour-agent` executable for the current OS.
pub fn agent_binary_filename() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "glamour-agent.exe"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "glamour-agent"
    }
}

/// Full path to the expected installed launcher wrapper inside `prefix`.
pub fn expected_launcher_path(prefix: &std::path::Path) -> PathBuf {
    prefix.join(launcher_filename())
}
