//! `glamour-agent` — Silent background Glamour engine launched via Steam Launch Options.
//!
//! Zero standalone app window: mounts `game/citadel/glamour/` cleanly, scans `addons/` +
//! `library/`, tails `console.log`, syncs with the Cloudflare Workers match room, and serves
//! Deadlock's Escape-menu Panorama UI over a local authenticated loopback bridge.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use serde::Serialize;

use glamour_agent::bridge_http::start_bridge_server_on_listener;
use glamour_agent::config::{
    GlamourSettings, default_cache_dir, default_config_dir, env_var_with_legacy,
    is_valid_server_url, migrate_legacy_synclock_config_if_needed, room_key_for_match,
};
use glamour_agent::doctor::{
    DoctorOptions, default_citadel_dir, normalize_citadel_dir, resolve_panorama_files_dir,
    run_doctor,
};
use glamour_agent::engine::GlamourEngine;
use glamour_agent::identity::{
    DeviceIdentity, random_session_token, short_prefix, unix_now_secs,
};
use glamour_agent::log_tailer::{MatchLifecycleEvent, spawn_console_tailer};
use glamour_agent::sync_client::SyncClient;
use glamour_agent::{derive_panorama_bridge_url, load_panorama_files_with_bridge};
use glamour_vfs::gameinfo::{install_glamour_search_path, remove_glamour_search_path};
use glamour_vrf::panorama_patch::{HOST_LAYOUT_PATH, patch_host_layout_scripts};
use glamour_vrf::vpk::VpkArchive;
use tokio::sync::{Notify, mpsc};

static READY_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeBeacon {
    pid: u32,
    port: u16,
    token: String,
    started_at_epoch_s: u64,
    version: String,
    mount_mode: String,
    citadel_dir: String,
    config_dir: String,
    server_url: String,
}

struct RuntimeBeaconGuard {
    path: PathBuf,
    pid: u32,
}

impl Drop for RuntimeBeaconGuard {
    fn drop(&mut self) {
        let should_remove = match std::fs::read_to_string(&self.path) {
            Ok(raw) => serde_json::from_str::<serde_json::Value>(&raw)
                .ok()
                .and_then(|v| v.get("pid").and_then(|p| p.as_u64()))
                .is_none_or(|p| p == u64::from(self.pid)),
            Err(_) => false,
        };
        if should_remove {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn runtime_state_dir() -> PathBuf {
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

fn write_runtime_beacon_atomic(path: &Path, beacon: &RuntimeBeacon) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    if !parent.as_os_str().is_empty() {
        #[cfg(unix)]
        let existed = parent.exists();
        std::fs::create_dir_all(parent)?;
        #[cfg(unix)]
        if !existed {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("runtime.json");
    let seq = READY_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
    let mut payload = serde_json::to_vec_pretty(beacon)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    payload.push(b'\n');

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    let write_res = (|| -> std::io::Result<()> {
        let mut f = opts.open(&tmp_path)?;
        f.write_all(&payload)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp_path, path)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    write_res
}

enum CliCommand {
    Run(CliArgs),
    Doctor(DoctorCliArgs),
}

struct DoctorCliArgs {
    json: bool,
    options: DoctorOptions,
}

struct CliArgs {
    citadel_dir: PathBuf,
    config_dir: PathBuf,
    explicit_config_dir: bool,
    panorama_dir: Option<PathBuf>,
    server_url: Option<String>,
    bridge_url: Option<String>,
    bridge_port: u16,
    ready_file: Option<PathBuf>,
    no_mount: bool,
    keep_gameinfo: bool,
    cleanup_gameinfo: bool,
    clear_quarantine: bool,
    verbose: bool,
}

struct GameInfoGuard {
    citadel_dir: PathBuf,
    restore_on_drop: bool,
}

impl Drop for GameInfoGuard {
    fn drop(&mut self) {
        if !self.restore_on_drop {
            return;
        }
        match remove_glamour_search_path(&self.citadel_dir) {
            Ok(true) => {
                eprintln!("[glamour-agent] restored gameinfo.gi (removed citadel/glamour)")
            }
            Ok(false) => {}
            Err(e) => eprintln!("[glamour-agent] warning: failed to restore gameinfo.gi: {e}"),
        }
    }
}

#[cfg(not(target_os = "linux"))]
struct WindowsMountGuard {
    session: Arc<std::sync::Mutex<glamour_vfs::windows_mount::WindowsMountSession>>,
    refresh_task: Option<tokio::task::JoinHandle<()>>,
}

#[cfg(not(target_os = "linux"))]
impl Drop for WindowsMountGuard {
    fn drop(&mut self) {
        if let Some(task) = self.refresh_task.take() {
            task.abort();
        }
        if let Ok(mut guard) = self.session.lock() {
            guard.teardown();
        }
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn utc_today_ymd() -> String {
    utc_ymd_from_unix_secs(unix_now_secs())
}

/// Converts Unix epoch seconds into an ISO-8601 UTC date string (`YYYY-MM-DD`).
fn utc_ymd_from_unix_secs(secs: u64) -> String {
    // Howard Hinnant's civil-from-days algorithm (exact proleptic Gregorian calendar).
    let z = (secs / 86_400) as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}")
}

fn write_ready_file_atomic(ready_path: &Path, port: u16, token: &str) -> std::io::Result<()> {
    let parent = ready_path.parent().unwrap_or_else(|| Path::new("."));
    if !parent.as_os_str().is_empty() {
        std::fs::create_dir_all(parent)?;
    }
    let file_name = ready_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("glamour-ready");
    let seq = READY_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
    let payload = format!("{{\"port\":{port},\"token\":\"{token}\"}}\n");

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    let write_res = (|| -> std::io::Result<()> {
        let mut f = opts.open(&tmp_path)?;
        f.write_all(payload.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp_path, ready_path)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    write_res
}

fn print_usage() {
    println!(
        "glamour-agent {}\n\n\
         Usage:\n\
         \x20 glamour-agent [OPTIONS]\n\
         \x20 glamour-agent doctor [DOCTOR OPTIONS]\n\n\
         Subcommands:\n\
         \x20 doctor                  Run read-only environment & installation diagnostics\n\n\
         Options:\n\
         \x20 --citadel-dir <PATH>    Path to Deadlock game/citadel directory\n\
         \x20 --config-dir <PATH>     Override Glamour config directory (settings.json, device.key, library/)\n\
         \x20 --panorama-dir <PATH>   Path to compiled Panorama UI dist/files directory\n\
         \x20 --server-url <URL>      Glamour sync server base URL (in-memory override)\n\
         \x20 --bridge-url <URL>      Override HTTPS URL for Panorama bridge.html\n\
         \x20 --bridge-port <PORT>    Localhost Escape-menu bridge port (default: 38471; 0 for ephemeral)\n\
         \x20 --ready-file <PATH>     File written atomically once mount & bridge are ready\n\
         \x20 --no-mount              Skip gameinfo.gi patching and virtual mount\n\
         \x20 --keep-gameinfo         Leave Game citadel/glamour in gameinfo.gi on exit\n\
         \x20 --cleanup-gameinfo      Remove Game citadel/glamour from gameinfo.gi and exit\n\
         \x20 --clear-quarantine      Clear all auto-quarantined peer hashes from settings.json and exit\n\
         \x20 --verbose               Log extra diagnostics\n\
         \x20 -h, --help              Print help and exit\n\
         \x20 -V, --version           Print version and exit\n\n\
         Doctor Options:\n\
         \x20 --json                  Output diagnostic report as pretty-printed JSON\n\
         \x20 --check-network         Probe live bridge.html and sync server health (5s timeout)\n\
         \x20 --citadel <DIR>         Path to Deadlock game/citadel (or Deadlock root)\n\
         \x20 --config-dir <PATH>     Override Glamour config directory\n\
         \x20 --panorama-dir <PATH>   Path to compiled Panorama UI dist/files or VPK\n\
         \x20 --bridge-url <URL>      Override bridge.html URL to probe\n\
         \x20 --server-url <URL>      Override sync server base URL to probe",
        env!("CARGO_PKG_VERSION")
    );
}

fn print_doctor_usage() {
    println!(
        "glamour-agent doctor ({})\n\n\
         Usage: glamour-agent doctor [OPTIONS]\n\n\
         Options:\n\
         \x20 --json                  Output diagnostic report as pretty-printed JSON\n\
         \x20 --check-network         Probe live bridge.html and sync server health (5s timeout)\n\
         \x20 --citadel <DIR>         Path to Deadlock game/citadel (or Deadlock root)\n\
         \x20 --citadel-dir <DIR>     Alias for --citadel\n\
         \x20 --config-dir <PATH>     Override Glamour config directory\n\
         \x20 --panorama-dir <PATH>   Path to compiled Panorama UI dist/files or VPK\n\
         \x20 --bridge-url <URL>      Override bridge.html URL to probe\n\
         \x20 --server-url <URL>      Override sync server base URL to probe\n\
         \x20 -h, --help              Print help and exit",
        env!("CARGO_PKG_VERSION")
    );
}

fn next_flag_value(args: &mut impl Iterator<Item = String>, flag: &str, usage_hint: &str) -> String {
    match args.next() {
        Some(v) if !v.is_empty() => v,
        _ => {
            eprintln!("Missing value for {flag}\n{usage_hint}");
            std::process::exit(2);
        }
    }
}

fn parse_port_or_exit(raw: &str) -> u16 {
    match raw.trim().parse::<u16>() {
        Ok(p) => p,
        Err(_) => {
            eprintln!("Invalid value for --bridge-port: '{raw}' (expected 0..=65535)\nRun 'glamour-agent --help' for usage.");
            std::process::exit(2);
        }
    }
}

fn parse_doctor_args(args: &mut impl Iterator<Item = String>) -> DoctorCliArgs {
    let mut json = false;
    let mut options = DoctorOptions::default();
    let usage_hint = "Run 'glamour-agent doctor --help' for usage.";

    while let Some(arg) = args.next() {
        if let Some(v) = arg
            .strip_prefix("--citadel=")
            .or_else(|| arg.strip_prefix("--citadel-dir="))
        {
            if v.is_empty() {
                eprintln!("Missing value for --citadel\n{usage_hint}");
                std::process::exit(2);
            }
            options.citadel_dir = PathBuf::from(v);
            continue;
        }
        if let Some(v) = arg.strip_prefix("--config-dir=") {
            if v.is_empty() {
                eprintln!("Missing value for --config-dir\n{usage_hint}");
                std::process::exit(2);
            }
            options.config_dir = PathBuf::from(v);
            continue;
        }
        if let Some(v) = arg.strip_prefix("--panorama-dir=") {
            if v.is_empty() {
                eprintln!("Missing value for --panorama-dir\n{usage_hint}");
                std::process::exit(2);
            }
            options.panorama_dir = Some(PathBuf::from(v));
            continue;
        }
        if let Some(v) = arg.strip_prefix("--bridge-url=") {
            if v.is_empty() {
                eprintln!("Missing value for --bridge-url\n{usage_hint}");
                std::process::exit(2);
            }
            options.bridge_url = Some(v.to_string());
            continue;
        }
        if let Some(v) = arg.strip_prefix("--server-url=") {
            if v.is_empty() {
                eprintln!("Missing value for --server-url\n{usage_hint}");
                std::process::exit(2);
            }
            options.server_url = Some(v.to_string());
            continue;
        }

        match arg.as_str() {
            "-h" | "--help" => {
                print_doctor_usage();
                std::process::exit(0);
            }
            "--json" => json = true,
            "--check-network" => options.check_network = true,
            "--citadel" | "--citadel-dir" => {
                options.citadel_dir = PathBuf::from(next_flag_value(args, &arg, usage_hint));
            }
            "--config-dir" => {
                options.config_dir = PathBuf::from(next_flag_value(args, &arg, usage_hint));
            }
            "--panorama-dir" => {
                options.panorama_dir = Some(PathBuf::from(next_flag_value(args, &arg, usage_hint)));
            }
            "--bridge-url" => {
                options.bridge_url = Some(next_flag_value(args, &arg, usage_hint));
            }
            "--server-url" => {
                options.server_url = Some(next_flag_value(args, &arg, usage_hint));
            }
            other => {
                eprintln!("Unknown doctor argument: {other}\n{usage_hint}");
                std::process::exit(2);
            }
        }
    }

    DoctorCliArgs { json, options }
}

fn parse_args() -> CliCommand {
    let mut args = std::env::args().skip(1).peekable();
    if args.peek().map(String::as_str) == Some("doctor") {
        let _ = args.next();
        return CliCommand::Doctor(parse_doctor_args(&mut args));
    }

    let usage_hint = "Run 'glamour-agent --help' for usage.";
    let mut citadel_dir = non_empty_env("DEADLOCK_CITADEL_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(default_citadel_dir);
    let mut config_dir = default_config_dir();
    let mut explicit_config_dir =
        env_var_with_legacy("GLAMOUR_CONFIG_DIR", "SYNCLOCK_CONFIG_DIR").is_some();
    let mut panorama_dir = None;
    let mut server_url = env_var_with_legacy("GLAMOUR_SERVER_URL", "SYNCLOCK_SERVER_URL");
    let mut bridge_url = env_var_with_legacy("GLAMOUR_BRIDGE_URL", "SYNCLOCK_BRIDGE_URL");
    let mut bridge_port: u16 = 38471;
    let mut ready_file = None;
    let mut no_mount = false;
    let mut keep_gameinfo = false;
    let mut cleanup_gameinfo = false;
    let mut clear_quarantine = false;
    let mut verbose = false;

    while let Some(arg) = args.next() {
        if let Some(v) = arg
            .strip_prefix("--citadel-dir=")
            .or_else(|| arg.strip_prefix("--citadel="))
        {
            if v.is_empty() {
                eprintln!("Missing value for --citadel-dir\n{usage_hint}");
                std::process::exit(2);
            }
            citadel_dir = PathBuf::from(v);
            continue;
        }
        if let Some(v) = arg.strip_prefix("--config-dir=") {
            if v.is_empty() {
                eprintln!("Missing value for --config-dir\n{usage_hint}");
                std::process::exit(2);
            }
            config_dir = PathBuf::from(v);
            explicit_config_dir = true;
            continue;
        }
        if let Some(v) = arg.strip_prefix("--panorama-dir=") {
            if v.is_empty() {
                eprintln!("Missing value for --panorama-dir\n{usage_hint}");
                std::process::exit(2);
            }
            panorama_dir = Some(PathBuf::from(v));
            continue;
        }
        if let Some(v) = arg.strip_prefix("--server-url=") {
            if v.is_empty() {
                eprintln!("Missing value for --server-url\n{usage_hint}");
                std::process::exit(2);
            }
            server_url = Some(v.to_string());
            continue;
        }
        if let Some(v) = arg.strip_prefix("--bridge-url=") {
            if v.is_empty() {
                eprintln!("Missing value for --bridge-url\n{usage_hint}");
                std::process::exit(2);
            }
            bridge_url = Some(v.to_string());
            continue;
        }
        if let Some(v) = arg.strip_prefix("--bridge-port=") {
            bridge_port = parse_port_or_exit(v);
            continue;
        }
        if let Some(v) = arg.strip_prefix("--ready-file=") {
            if v.is_empty() {
                eprintln!("Missing value for --ready-file\n{usage_hint}");
                std::process::exit(2);
            }
            ready_file = Some(PathBuf::from(v));
            continue;
        }

        match arg.as_str() {
            "-h" | "--help" => {
                print_usage();
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("glamour-agent {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "--citadel-dir" | "--citadel" => {
                citadel_dir = PathBuf::from(next_flag_value(&mut args, &arg, usage_hint));
            }
            "--config-dir" => {
                config_dir = PathBuf::from(next_flag_value(&mut args, &arg, usage_hint));
                explicit_config_dir = true;
            }
            "--panorama-dir" => {
                panorama_dir = Some(PathBuf::from(next_flag_value(&mut args, &arg, usage_hint)));
            }
            "--server-url" => {
                server_url = Some(next_flag_value(&mut args, &arg, usage_hint));
            }
            "--bridge-url" => {
                bridge_url = Some(next_flag_value(&mut args, &arg, usage_hint));
            }
            "--bridge-port" => {
                let raw = next_flag_value(&mut args, &arg, usage_hint);
                bridge_port = parse_port_or_exit(&raw);
            }
            "--ready-file" => {
                ready_file = Some(PathBuf::from(next_flag_value(&mut args, &arg, usage_hint)));
            }
            "--no-mount" => no_mount = true,
            "--keep-gameinfo" => keep_gameinfo = true,
            "--cleanup-gameinfo" => cleanup_gameinfo = true,
            "--clear-quarantine" => clear_quarantine = true,
            "--verbose" => verbose = true,
            other => {
                eprintln!("Unknown argument: {other}\n{usage_hint}");
                std::process::exit(2);
            }
        }
    }

    CliCommand::Run(CliArgs {
        citadel_dir: normalize_citadel_dir(citadel_dir),
        config_dir,
        explicit_config_dir,
        panorama_dir,
        server_url,
        bridge_url,
        bridge_port,
        ready_file,
        no_mount,
        keep_gameinfo,
        cleanup_gameinfo,
        clear_quarantine,
        verbose,
    })
}

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("[glamour-agent] fatal: {e}");
        std::process::exit(1);
    }
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        let mut sigint = signal(SignalKind::interrupt()).ok();
        let mut sighup = signal(SignalKind::hangup()).ok();
        tokio::select! {
            _ = async {
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
            _ = async {
                if let Some(ref mut s) = sigint {
                    s.recv().await;
                } else {
                    let _ = tokio::signal::ctrl_c().await;
                }
            } => {}
            _ = async {
                if let Some(ref mut s) = sighup {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(windows)]
    {
        use tokio::signal::windows;
        let mut sig_c = windows::ctrl_c().ok();
        let mut sig_break = windows::ctrl_break().ok();
        let mut sig_close = windows::ctrl_close().ok();
        let mut sig_shutdown = windows::ctrl_shutdown().ok();
        tokio::select! {
            _ = async {
                if let Some(ref mut s) = sig_c {
                    s.recv().await;
                } else {
                    let _ = tokio::signal::ctrl_c().await;
                }
            } => {}
            _ = async {
                if let Some(ref mut s) = sig_break {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
            _ = async {
                if let Some(ref mut s) = sig_close {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
            _ = async {
                if let Some(ref mut s) = sig_shutdown {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(target_os = "linux")]
fn cleanup_linux_fuse_mountpoint(citadel_dir: &Path) {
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
            let mut unmounted = false;
            for bin in ["fusermount3", "fusermount"] {
                if let Ok(status) = std::process::Command::new(bin)
                    .args(["-uz"])
                    .arg(&mountpoint)
                    .status()
                    && status.success()
                {
                    eprintln!(
                        "[glamour-agent] unmounted stale FUSE mount at {} via {bin}",
                        mountpoint.display()
                    );
                    unmounted = true;
                    break;
                }
            }
            if !unmounted {
                eprintln!(
                    "[glamour-agent] warning: could not unmount FUSE mountpoint at {}",
                    mountpoint.display()
                );
            }
        }
        // Remove leftover empty directory if it is no longer mounted.
        if mountpoint.is_dir() {
            let _ = std::fs::remove_dir(&mountpoint);
        }
    }
}

async fn cancel_active_match(
    active_match_cancel: &mut Option<mpsc::Sender<()>>,
    active_match_task: &mut Option<tokio::task::JoinHandle<()>>,
) {
    if let Some(cancel) = active_match_cancel.take() {
        let _ = cancel.send(()).await;
    }
    if let Some(mut task) = active_match_task.take()
        && tokio::time::timeout(Duration::from_millis(500), &mut task)
            .await
            .is_err()
    {
        task.abort();
        eprintln!(
            "[glamour-agent] warning: match session shutdown exceeded 500ms timeout; aborted task"
        );
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let cli = match parse_args() {
        CliCommand::Doctor(doc) => {
            let report = run_doctor(&doc.options).await;
            if doc.json {
                println!("{}", report.to_json_pretty()?);
            } else {
                print!("{}", report.format_human());
            }
            std::process::exit(report.exit_code());
        }
        CliCommand::Run(cli) => cli,
    };

    if cli.clear_quarantine {
        let settings_path = cli.config_dir.join("settings.json");
        let mut settings = GlamourSettings::load_or_default(&settings_path);
        let cleared = settings.quarantined_hashes.len();
        if cleared > 0 {
            settings.quarantined_hashes.clear();
            settings.save(&settings_path)?;
        }
        let sentinel_path = default_cache_dir().join("active_peers.json");
        let _ = std::fs::remove_file(&sentinel_path);
        eprintln!(
            "[glamour-agent] cleared {cleared} quarantined peer hash(es) in {}",
            settings_path.display()
        );
        return Ok(());
    }

    if cli.cleanup_gameinfo {
        let removed = remove_glamour_search_path(&cli.citadel_dir)?;
        if removed {
            eprintln!("[glamour-agent] removed citadel/glamour from gameinfo.gi");
        }
        #[cfg(target_os = "linux")]
        cleanup_linux_fuse_mountpoint(&cli.citadel_dir);
        #[cfg(not(target_os = "linux"))]
        if let Err(e) = glamour_vfs::windows_mount::cleanup_glamour_mountpoint(&cli.citadel_dir)
        {
            eprintln!("[glamour-agent] mountpoint cleanup warning: {e}");
        }
        return Ok(());
    }

    let cfg_dir = cli.config_dir;
    if !cli.explicit_config_dir
        && let Err(e) = migrate_legacy_synclock_config_if_needed(&cfg_dir)
    {
        eprintln!("[glamour-agent] warning: legacy Synclock config migration skipped: {e}");
    }
    let cache_dir = default_cache_dir();
    let library_dir = cfg_dir.join("library");
    std::fs::create_dir_all(&library_dir)?;

    let identity = DeviceIdentity::load_or_create(&cfg_dir.join("device.key"))?;
    let token = random_session_token();

    let settings_path = cfg_dir.join("settings.json");
    let preloaded_settings = GlamourSettings::load_or_default(&settings_path);
    let validated_cli_server_url = cli
        .server_url
        .as_deref()
        .map(|s| s.trim().trim_end_matches('/'))
        .filter(|s| is_valid_server_url(s));
    let effective_server_url = validated_cli_server_url
        .unwrap_or(&preloaded_settings.server_url);
    let beacon_server_url = effective_server_url.to_string();
    let effective_bridge_url =
        derive_panorama_bridge_url(cli.bridge_url.as_deref(), effective_server_url);

    // Bind the local bridge listener BEFORE loading Panorama files so `--bridge-port 0`
    // bakes the actual OS-assigned port into `glamour_config.vjs_c`.
    let bridge_listener = tokio::net::TcpListener::bind(("127.0.0.1", cli.bridge_port)).await?;
    let bound_port = bridge_listener.local_addr()?.port();

    let stock_vpk = Arc::new(VpkArchive::open(cli.citadel_dir.join("pak01_dir.vpk"))?);
    let resolved_panorama_dir = resolve_panorama_files_dir(cli.panorama_dir.as_deref());
    let mut panorama_files = resolved_panorama_dir
        .as_deref()
        .map(|d| {
            load_panorama_files_with_bridge(
                d,
                bound_port,
                &token,
                Some(effective_bridge_url.as_str()),
            )
        })
        .unwrap_or_default();

    if panorama_files.contains_key("panorama/scripts/glamour.vjs_c")
        && !panorama_files.contains_key(HOST_LAYOUT_PATH)
    {
        match stock_vpk
            .read_entry(HOST_LAYOUT_PATH)
            .and_then(|raw| patch_host_layout_scripts(&raw))
        {
            Ok(patched) => {
                eprintln!(
                    "[glamour-agent] patched stock {} at runtime ({} bytes)",
                    HOST_LAYOUT_PATH,
                    patched.len()
                );
                panorama_files.insert(HOST_LAYOUT_PATH.to_string(), patched);
            }
            Err(e) => {
                eprintln!(
                    "[glamour-agent] warning: runtime host layout patch of {} failed: {e}",
                    HOST_LAYOUT_PATH
                );
            }
        }
    }

    let engine = GlamourEngine::initialize(
        identity,
        stock_vpk,
        &cli.citadel_dir.join("addons"),
        &library_dir,
        settings_path,
        cache_dir,
        panorama_files,
        cli.verbose,
    )?;

    if let Some(url) = cli.server_url {
        engine.set_server_url_override(url);
    }

    let shutdown_notify = Arc::new(Notify::new());
    let clean_exit = Arc::new(AtomicBool::new(true));
    let sync_client = SyncClient::new(Arc::clone(&engine));
    let (bridge_addr, bridge_handle) = start_bridge_server_on_listener(
        bridge_listener,
        Arc::clone(&engine),
        sync_client.clone(),
        token.clone(),
        Some(effective_bridge_url.as_str()),
        Some(Arc::clone(&shutdown_notify)),
        Some(Arc::clone(&clean_exit)),
    )?;

    // Mount virtual VPK filesystem BEFORE patching gameinfo.gi so failed startups never touch gameinfo.gi.
    // Declaring `_gameinfo_guard` after `_fuse_session` / `_win_mount` guarantees `gameinfo.gi` is
    // restored FIRST on exit before the virtual mount is unmounted.
    #[cfg(target_os = "linux")]
    let (_fuse_session, beacon_mount_mode) = if !cli.no_mount {
        let mountpoint = cli.citadel_dir.join("glamour");
        let sess = glamour_vfs::fuse_fs::GlamourFuseFs::spawn_mount(
            Arc::clone(&engine.bank),
            &mountpoint,
        )?;
        engine.set_mount_mode("fuse");
        (Some(sess), "fuse3")
    } else {
        engine.set_mount_mode("none");
        (None, "no_mount")
    };

    #[cfg(not(target_os = "linux"))]
    let (_win_mount, beacon_mount_mode) = if !cli.no_mount {
        let session = glamour_vfs::windows_mount::WindowsMountSession::mount(
            Arc::clone(&engine.bank),
            &cli.citadel_dir,
        )?;
        let is_direct = matches!(
            session.mode(),
            glamour_vfs::windows_mount::WindowsMountMode::DirectMaterialized
        );
        let mount_mode_str = match session.mode() {
            glamour_vfs::windows_mount::WindowsMountMode::WinFsp => {
                engine.set_mount_mode("winfsp");
                eprintln!(
                    "[glamour-agent] mounted WinFsp live virtual VPK at {}",
                    session.mountpoint().display()
                );
                "winfsp"
            }
            glamour_vfs::windows_mount::WindowsMountMode::LoopbackWebDav { port, unc_target } => {
                engine.set_mount_mode("webdav");
                eprintln!(
                    "[glamour-agent] mounted loopback WebDAV at {} -> {unc_target} (port={port})",
                    session.mountpoint().display()
                );
                "webdav"
            }
            glamour_vfs::windows_mount::WindowsMountMode::DirectMaterialized => {
                engine.set_mount_mode("direct");
                let reason = session.fallback_reason().unwrap_or("direct fallback");
                eprintln!(
                    "[glamour-agent] mounted static local-only fallback at {} ({reason})",
                    session.mountpoint().display()
                );
                "direct"
            }
        };
        let shared = Arc::new(std::sync::Mutex::new(session));
        let refresh_task = if is_direct {
            let mut bank_rx = engine.subscribe_bank_mutated();
            let shared_ref = Arc::clone(&shared);
            Some(tokio::spawn(async move {
                while let Ok(()) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) =
                    bank_rx.recv().await
                {
                    // Debounce rapid burst mutations (e.g., applying a multi-hero pack).
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    while bank_rx.try_recv().is_ok() {}
                    let sess = Arc::clone(&shared_ref);
                    let res = tokio::task::spawn_blocking(move || {
                        let mut guard = sess.lock().ok()?;
                        Some(guard.refresh_materialized())
                    })
                    .await;
                    if let Ok(Some(Err(e))) = res {
                        eprintln!(
                            "[glamour-agent] direct-file refresh skipped (file may be locked by Deadlock): {e}"
                        );
                    }
                }
            }))
        } else {
            None
        };
        (
            Some(WindowsMountGuard {
                session: shared,
                refresh_task,
            }),
            mount_mode_str,
        )
    } else {
        engine.set_mount_mode("none");
        (None, "no_mount")
    };

    let _gameinfo_guard = if !cli.no_mount {
        let today = utc_today_ymd();
        let _ = install_glamour_search_path(&cli.citadel_dir, &today)?;
        Some(GameInfoGuard {
            citadel_dir: cli.citadel_dir.clone(),
            restore_on_drop: !cli.keep_gameinfo,
        })
    } else {
        None
    };

    let beacon_path = runtime_state_dir().join("runtime.json");
    let beacon = RuntimeBeacon {
        pid: std::process::id(),
        port: bridge_addr.port(),
        token: token.clone(),
        started_at_epoch_s: unix_now_secs(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        mount_mode: beacon_mount_mode.to_string(),
        citadel_dir: cli.citadel_dir.to_string_lossy().into_owned(),
        config_dir: cfg_dir.to_string_lossy().into_owned(),
        server_url: beacon_server_url,
    };
    let _runtime_beacon_guard = match write_runtime_beacon_atomic(&beacon_path, &beacon) {
        Ok(()) => Some(RuntimeBeaconGuard {
            path: beacon_path,
            pid: beacon.pid,
        }),
        Err(e) => {
            eprintln!(
                "[glamour-agent] warning: failed to write runtime beacon {}: {e}",
                beacon_path.display()
            );
            None
        }
    };

    if let Some(ready_path) = &cli.ready_file
        && let Err(e) = write_ready_file_atomic(ready_path, bridge_addr.port(), &token)
    {
        eprintln!(
            "[glamour-agent] warning: failed to write ready file {}: {e}",
            ready_path.display()
        );
    }

    eprintln!(
        "[glamour-agent] ready | heroes={} | bridge=http://{} | device={}",
        engine.catalog.heroes.len(),
        bridge_addr,
        short_prefix(&engine.identity.device_id, 12)
    );

    // Wire safe non-mounting background blob prefetch when Deadlock reads a hero's `.vmdl_c`
    // during `Map: "start"` while an unconfirmed remote peer has a policy-allowed mod for it.
    let sc_prefetch = sync_client.clone();
    let rt_handle = tokio::runtime::Handle::current();
    engine
        .bank
        .set_hero_visual_read_callback(Some(Arc::new(move |hero_slug: &str| {
            let sc = sc_prefetch.clone();
            let slug = hero_slug.to_string();
            rt_handle.spawn(async move {
                sc.prefetch_unconfirmed_hero_mods(&slug).await;
            });
        })));

    // Kick off background registry hash lookup & personal slice upload.
    let bg_sync = sync_client.clone();
    tokio::spawn(async move {
        bg_sync.sync_local_loadout_to_registry().await;
    });

    // Tail Deadlock's console.log for live match discovery.
    let (log_tx, mut log_rx) = mpsc::unbounded_channel();
    let tailer = spawn_console_tailer(cli.citadel_dir.join("console.log"), log_tx);
    let mut log_stream_open = true;

    let mut active_match_key: Option<(String, String)> = None;
    let mut active_match_cancel: Option<mpsc::Sender<()>> = None;
    let mut active_match_task: Option<tokio::task::JoinHandle<()>> = None;

    let shutdown = wait_for_shutdown_signal();
    tokio::pin!(shutdown);

    loop {
        tokio::select! {
            _ = &mut shutdown => {
                eprintln!("[glamour-agent] shutting down cleanly...");
                break;
            }
            _ = shutdown_notify.notified() => {
                eprintln!("[glamour-agent] shutdown requested via bridge; cleaning up...");
                break;
            }
            maybe_ev = log_rx.recv(), if log_stream_open => {
                let Some(ev) = maybe_ev else {
                    eprintln!("[glamour-agent] warning: console.log tailer channel closed unexpectedly");
                    log_stream_open = false;
                    continue;
                };
                match ev {
                    MatchLifecycleEvent::MatchFound { lobby_id, match_id } => {
                        let key = (lobby_id.clone(), match_id.clone());
                        if active_match_key.as_ref() == Some(&key) && engine.in_match() {
                            continue;
                        }
                        cancel_active_match(&mut active_match_cancel, &mut active_match_task).await;
                        active_match_key = Some(key);
                        let wait_budget = engine.on_match_found(match_id.clone());
                        let room_key = room_key_for_match(&match_id, &lobby_id);
                        let (cancel_tx, cancel_rx) = mpsc::channel(1);
                        active_match_cancel = Some(cancel_tx);
                        let sc = sync_client.clone();
                        active_match_task = Some(tokio::spawn(async move {
                            sc.run_match_session(room_key, wait_budget, cancel_rx).await;
                        }));
                    }
                    MatchLifecycleEvent::MatchEnded { match_id, .. } => {
                        if engine.match_id().as_deref() != Some(match_id.as_str()) {
                            continue;
                        }
                        active_match_key = None;
                        cancel_active_match(&mut active_match_cancel, &mut active_match_task).await;
                        engine.on_match_ended();
                    }
                    MatchLifecycleEvent::ReturnedToHideout => {
                        // Do NOT cancel the active MatchRoom WS or wipe peer skins here:
                        // Deadlock's "Disconnect & Reload Skins -> Rejoin" visits `dl_hideout`
                        // briefly without destroying the match lobby.
                        engine.on_returned_to_hideout();
                    }
                    MatchLifecycleEvent::MapLoading { map_name } => {
                        engine.on_map_loading(&map_name);
                    }
                    MatchLifecycleEvent::LocalServerSpawned { map_name } => {
                        // Entering a local solo sandbox (not Hideout) terminates any prior match session.
                        if map_name != "dl_hideout" {
                            active_match_key = None;
                            cancel_active_match(&mut active_match_cancel, &mut active_match_task).await;
                            engine.on_match_ended();
                        }
                        engine.on_local_server_spawned(&map_name);
                    }
                    MatchLifecycleEvent::ServerConnected { is_local, .. } => {
                        engine.on_server_connected(is_local);
                    }
                    MatchLifecycleEvent::ConnectingToServer { .. } => {
                        engine.on_server_connected(false);
                    }
                    MatchLifecycleEvent::GameStateChanged { .. } => {}
                }
            }
        }
    }

    tailer.abort();
    let clean = clean_exit.load(Ordering::Acquire);
    engine.finish_crash_sentinel(clean);
    shutdown_notify.notify_waiters();
    let _ = tokio::time::timeout(Duration::from_millis(250), bridge_handle).await;
    cancel_active_match(&mut active_match_cancel, &mut active_match_task).await;
    if !clean {
        eprintln!(
            "[glamour-agent] unclean game exit reported (?clean=false); preserving crash sentinel for next-launch quarantine"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_ymd_formats_epoch_and_leap_dates() {
        assert_eq!(utc_ymd_from_unix_secs(0), "1970-01-01");
        assert_eq!(utc_ymd_from_unix_secs(1_709_164_800), "2024-02-29");
        assert_eq!(utc_ymd_from_unix_secs(1_796_688_000), "2026-12-08");
    }

    #[test]
    fn runtime_beacon_writes_camel_case_json_and_drops_cleanly() {
        let dir = std::env::temp_dir().join(format!(
            "glamour_beacon_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("runtime.json");

        let beacon = RuntimeBeacon {
            pid: 4242,
            port: 38471,
            token: "tok123".into(),
            started_at_epoch_s: 1_700_000_000,
            version: "0.1.3".into(),
            mount_mode: "fuse3".into(),
            citadel_dir: "/games/deadlock/game/citadel".into(),
            config_dir: "/home/u/.config/glamour".into(),
            server_url: "https://glamour.rndaom.com".into(),
        };
        write_runtime_beacon_atomic(&path, &beacon).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        let val: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(val["pid"], 4242);
        assert_eq!(val["port"], 38471);
        assert_eq!(val["token"], "tok123");
        assert_eq!(val["startedAtEpochS"], 1_700_000_000);
        assert_eq!(val["mountMode"], "fuse3");
        assert_eq!(val["citadelDir"], "/games/deadlock/game/citadel");
        assert_eq!(val["configDir"], "/home/u/.config/glamour");
        assert_eq!(val["serverUrl"], "https://glamour.rndaom.com");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Guard with non-matching PID must not delete another process's beacon.
        {
            let _other = RuntimeBeaconGuard {
                path: path.clone(),
                pid: 9999,
            };
        }
        assert!(path.exists());

        // Guard with matching PID removes the beacon cleanly on Drop.
        {
            let _mine = RuntimeBeaconGuard {
                path: path.clone(),
                pid: 4242,
            };
        }
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
