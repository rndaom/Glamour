//! `glamour-desktop-core` — Cross-platform GUI-free core library for Glamour's standalone
//! desktop application.
//!
//! Provides branding metadata, format-preserving Steam VDF discovery/editing, 1-click runtime
//! provisioning & uninstall, live `glamour-agent` bridge status/command forwarding, offline +
//! live Wardrobe management, local hero portrait extraction, unified health diagnostics, and
//! GitHub Releases SemVer update checking.

pub mod branding;
pub mod health;
pub mod installer_sync;
pub mod mod_overview;
pub mod runtime_status;
pub mod steam_vdf;
pub mod updater;

pub use glamour_agent::config::{
    SettingsPatch, GlamourSettings, UiCommand, default_cache_dir, default_config_dir,
};
pub use glamour_agent::doctor::{DoctorCheck, DoctorOptions, DoctorReport, DoctorStatus};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("HTTP status {status} from {url}")]
    HttpStatus { status: u16, url: String },
    #[error("Glamour agent error: {0}")]
    Agent(#[from] glamour_agent::Error),
    #[error("Glamour VFS error: {0}")]
    Vfs(#[from] glamour_vfs::Error),
    #[error("Glamour VRF error: {0}")]
    Vrf(#[from] glamour_vrf::Error),
    #[error("VDF parse error: {0}")]
    VdfParse(String),
    #[error("Runtime bundle missing: {0}")]
    BundleNotFound(String),
    #[error("Process error: {0}")]
    Process(String),
    #[error("Invalid input: {0}")]
    InvalidInput(String),
}

pub type Result<T> = std::result::Result<T, Error>;
