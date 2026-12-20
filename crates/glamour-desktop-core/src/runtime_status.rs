//! Live `glamour-agent` discovery via `runtime.json`, bridge status polling, live command
//! forwarding, and token-redacted agent log tailing.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use glamour_agent::config::{GlamourSettings, default_config_dir};

use crate::branding::{agent_log_path, runtime_beacon_path};
use crate::steam_vdf::discover_steam;
use crate::{Error, Result};

const BRIDGE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_LOG_TAIL_BYTES: u64 = 256 * 1024;

static BRIDGE_HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

fn bridge_http_client() -> Result<&'static reqwest::Client> {
    if let Some(c) = BRIDGE_HTTP_CLIENT.get() {
        return Ok(c);
    }
    let built = reqwest::Client::builder()
        .timeout(BRIDGE_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let _ = BRIDGE_HTTP_CLIENT.set(built);
    Ok(BRIDGE_HTTP_CLIENT.get().expect("client initialized"))
}

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeBeacon {
    pub pid: u32,
    pub port: u16,
    pub token: String,
    pub started_at_epoch_s: u64,
    pub version: String,
    pub mount_mode: String,
    pub citadel_dir: String,
    pub config_dir: String,
    pub server_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveRuntimeStatus {
    /// `"in_match" | "in_hideout" | "running" | "ready" | "setup_needed"`
    pub state: String,
    pub agent_running: bool,
    pub agent_pid: Option<u32>,
    pub agent_version: Option<String>,
    pub mount_mode: Option<String>,
    pub bridge_port: Option<u16>,
    pub live_snapshot: Option<serde_json::Value>,
    pub steam_configured: bool,
    pub deadlock_found: bool,
    pub server_url: String,
}

/// Checks whether an OS process with the given PID is currently alive (and not a zombie on Linux).
pub fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        let proc_dir = format!("/proc/{pid}");
        let p = Path::new(&proc_dir);
        if !p.exists() {
            return false;
        }
        if let Ok(stat) = std::fs::read_to_string(p.join("stat"))
            && let Some(rparen) = stat.rfind(')')
            && stat[rparen + 1..].trim_start().starts_with('Z')
        {
            return false;
        }
        true
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(alive) = crate::steam_vdf::windows_pid_exists(pid) {
            return alive;
        }
        use std::os::windows::process::CommandExt;
        let filter = format!("PID eq {pid}");
        let Ok(out) = std::process::Command::new("tasklist")
            .args(["/FI", &filter, "/FO", "CSV", "/NH"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        else {
            return false;
        };
        if !out.status.success() {
            return false;
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let needle = format!(",\"{pid}\",");
        stdout.contains(&needle)
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = pid;
        false
    }
}

/// Checks whether `pid` is alive AND actually belongs to a `glamour-agent` process (guards
/// against OS PID reuse leaving a stale `runtime.json` alive after a crash/reboot).
pub fn is_glamour_agent_pid(pid: u32) -> bool {
    if !is_pid_alive(pid) {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        let proc_dir = format!("/proc/{pid}");
        let p = Path::new(&proc_dir);
        if let Ok(comm) = std::fs::read_to_string(p.join("comm")) {
            let trimmed = comm.trim();
            if trimmed.eq_ignore_ascii_case("glamour-agent")
                || trimmed.eq_ignore_ascii_case("glamour_agent")
            {
                return true;
            }
        }
        if let Ok(exe) = std::fs::read_link(p.join("exe"))
            && let Some(name) = exe.file_name().and_then(|s| s.to_str())
        {
            let clean = name.strip_suffix(" (deleted)").unwrap_or(name);
            if clean.eq_ignore_ascii_case("glamour-agent") {
                return true;
            }
        }
        false
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(matches) = crate::steam_vdf::windows_pid_matches_exe(pid, "glamour-agent.exe") {
            return matches;
        }
        use std::os::windows::process::CommandExt;
        let filter = format!("PID eq {pid}");
        let Ok(out) = std::process::Command::new("tasklist")
            .args(["/FI", &filter, "/FO", "CSV", "/NH"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        else {
            return false;
        };
        if !out.status.success() {
            return false;
        }
        let stdout = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
        stdout.contains("\"glamour-agent.exe\"") && stdout.contains(&format!(",\"{pid}\","))
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        false
    }
}

/// Reads the live runtime beacon from `runtime.json`, cleaning it up automatically if its PID is
/// dead or recycled to an unrelated process.
pub fn read_live_beacon() -> Option<RuntimeBeacon> {
    read_live_beacon_at(&runtime_beacon_path(), is_glamour_agent_pid)
}

/// Reads and validates a runtime beacon at an explicit path using a custom PID-liveness predicate.
pub fn read_live_beacon_at(
    beacon_path: &Path,
    pid_alive: impl Fn(u32) -> bool,
) -> Option<RuntimeBeacon> {
    let raw = std::fs::read_to_string(beacon_path).ok()?;
    let beacon: RuntimeBeacon = match serde_json::from_str(&raw) {
        Ok(b) => b,
        Err(_) => {
            let _ = std::fs::remove_file(beacon_path);
            return None;
        }
    };
    if !pid_alive(beacon.pid) {
        let _ = std::fs::remove_file(beacon_path);
        return None;
    }
    Some(beacon)
}

/// Queries live agent status and combines it with Steam/Deadlock readiness.
pub async fn get_live_runtime_status(
    prefix_override: Option<&Path>,
    citadel_override: Option<&Path>,
    config_dir_override: Option<&Path>,
) -> LiveRuntimeStatus {
    let steam = discover_steam(prefix_override, citadel_override);
    let steam_configured = steam.launch_options_ready();
    let deadlock_found = steam.deadlock_citadel_dir.is_some();

    let cfg_dir = config_dir_override
        .map(Path::to_path_buf)
        .unwrap_or_else(default_config_dir);
    let settings = GlamourSettings::load_or_default(&cfg_dir.join("settings.json"));

    let beacon_path = runtime_beacon_path();
    get_live_runtime_status_with_beacon(
        &beacon_path,
        steam_configured,
        deadlock_found,
        settings.server_url,
    )
    .await
}

pub async fn get_live_runtime_status_with_beacon(
    beacon_path: &Path,
    steam_configured: bool,
    deadlock_found: bool,
    default_server_url: String,
) -> LiveRuntimeStatus {
    if let Some(beacon) = read_live_beacon_at(beacon_path, is_pid_alive) {
        let live_snapshot = fetch_bridge_state(&beacon).await.ok();
        // If the bridge did not respond AND the PID does not belong to glamour-agent,
        // treat the beacon as a stale PID-recycled file and clean it up immediately.
        if live_snapshot.is_none() && !is_glamour_agent_pid(beacon.pid) {
            let _ = std::fs::remove_file(beacon_path);
        } else {
            let state = derive_live_state(live_snapshot.as_ref());
            return LiveRuntimeStatus {
                state,
                agent_running: true,
                agent_pid: Some(beacon.pid),
                agent_version: Some(beacon.version),
                mount_mode: Some(beacon.mount_mode),
                bridge_port: Some(beacon.port),
                live_snapshot,
                steam_configured,
                deadlock_found,
                server_url: if beacon.server_url.trim().is_empty() {
                    default_server_url
                } else {
                    beacon.server_url
                },
            };
        }
    }

    let state = if steam_configured && deadlock_found {
        "ready"
    } else {
        "setup_needed"
    };

    LiveRuntimeStatus {
        state: state.to_string(),
        agent_running: false,
        agent_pid: None,
        agent_version: None,
        mount_mode: None,
        bridge_port: None,
        live_snapshot: None,
        steam_configured,
        deadlock_found,
        server_url: default_server_url,
    }
}

fn derive_live_state(snapshot: Option<&serde_json::Value>) -> String {
    if let Some(snap) = snapshot
        && let Some(ms) = snap.get("matchState")
    {
        if ms.get("inMatch").and_then(|v| v.as_bool()).unwrap_or(false) {
            return "in_match".to_string();
        }
        if ms
            .get("currentMap")
            .and_then(|v| v.as_str())
            .is_some_and(|m| m.eq_ignore_ascii_case("dl_hideout"))
        {
            return "in_hideout".to_string();
        }
    }
    "running".to_string()
}

async fn fetch_bridge_state(beacon: &RuntimeBeacon) -> Result<serde_json::Value> {
    let client = bridge_http_client()?;
    let url = format!("http://127.0.0.1:{}/api/state", beacon.port);
    let resp = client
        .get(&url)
        .header("X-Glamour-Token", &beacon.token)
        .send()
        .await?;
    if !resp.status().is_success() {
        return Err(Error::HttpStatus {
            status: resp.status().as_u16(),
            url,
        });
    }
    Ok(resp.json::<serde_json::Value>().await?)
}

/// Forwards a `UiCommand` JSON payload to a running `glamour-agent` bridge (`POST /api/cmd`).
///
/// Returns `Ok(true)` if the live agent accepted the command, `Ok(false)` if no agent is running.
pub async fn forward_live_command(cmd: &serde_json::Value) -> Result<bool> {
    forward_live_command_at(&runtime_beacon_path(), cmd).await
}

pub async fn forward_live_command_at(
    beacon_path: &Path,
    cmd: &serde_json::Value,
) -> Result<bool> {
    forward_scoped_command(beacon_path, None, cmd).await
}

pub(crate) async fn forward_config_command(
    config_dir: &Path,
    cmd: &serde_json::Value,
) -> Result<bool> {
    forward_scoped_command(&runtime_beacon_path(), Some(config_dir), cmd).await
}

async fn forward_scoped_command(
    beacon_path: &Path,
    config_dir: Option<&Path>,
    cmd: &serde_json::Value,
) -> Result<bool> {
    let Some(beacon) = read_live_beacon_at(beacon_path, is_pid_alive) else {
        return Ok(false);
    };
    if let Some(dir) = config_dir {
        let live = Path::new(&beacon.config_dir);
        if dir != live && !matches!((dir.canonicalize(), live.canonicalize()),
            (Ok(a), Ok(b)) if a == b)
        {
            return Ok(false);
        }
    }
    // The settings file may have changed since the player opened the menu.
    if cmd["cmd"] == "unquarantine_hash" && let Some(hash) = cmd.get("hash") {
        let Some(hash) = hash.as_str() else { return Ok(false) };
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(false);
        }
        let snapshot = fetch_bridge_state(&beacon).await?;
        let blocked = snapshot["settings"]["quarantinedHashes"].as_array();
        if !blocked.is_some_and(|list| list.iter().any(|h| {
            h.as_str().is_some_and(|s| s.eq_ignore_ascii_case(hash))
        })) {
            return Ok(false);
        }
    }
    let client = bridge_http_client()?;
    let url = format!("http://127.0.0.1:{}/api/cmd", beacon.port);
    let resp = match client
        .post(&url)
        .header("X-Glamour-Token", &beacon.token)
        .json(cmd)
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => {
            if !is_glamour_agent_pid(beacon.pid) {
                let _ = std::fs::remove_file(beacon_path);
            }
            return Ok(false);
        }
    };
    if resp.status().is_success() {
        return Ok(true);
    }
    Err(Error::HttpStatus {
        status: resp.status().as_u16(),
        url,
    })
}

/// Reads the last `max_lines` of `glamour-agent.log`, redacting any session tokens.
pub fn read_recent_logs(max_lines: usize) -> Vec<String> {
    read_recent_logs_from(&agent_log_path(), max_lines)
}

/// Reads up to `max_lines` from the tail of `path`, redacting any session tokens.
pub fn read_recent_logs_from(path: &Path, max_lines: usize) -> Vec<String> {
    if max_lines == 0 {
        return Vec::new();
    }
    let Ok(mut file) = File::open(path) else {
        return Vec::new();
    };
    let Ok(meta) = file.metadata() else {
        return Vec::new();
    };
    let file_len = meta.len();
    let start_offset = file_len.saturating_sub(MAX_LOG_TAIL_BYTES);
    if start_offset > 0 && file.seek(SeekFrom::Start(start_offset)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.lines().collect();
    // If we seeked into the middle of a line, drop the partial first line.
    if start_offset > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    let start_idx = lines.len().saturating_sub(max_lines);
    lines[start_idx..]
        .iter()
        .map(|line| redact_log_line(line))
        .collect()
}

/// Redacts local bridge session tokens from log lines (`token=...`, `"token": "..."`,
/// `X-Glamour-Token: ...`, legacy `X-Synclock-Token: ...`, `Authorization: Bearer ...`).
pub fn redact_log_line(line: &str) -> String {
    let mut out = redact_query_token(line);
    out = redact_json_token(&out);
    out = redact_header_secret(&out, "x-glamour-token:");
    out = redact_header_secret(&out, "x-synclock-token:");
    out = redact_header_secret(&out, "authorization: bearer ");
    out
}

fn redact_query_token(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = find_ascii_case_insensitive(rest, "token=") {
        // Ensure boundary before `token=` (start of string or non-alphanumeric delimiter like `?`, `&`, whitespace, quote).
        let boundary_ok = pos == 0
            || !rest[..pos]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        let prefix_end = pos + "token=".len();
        if !boundary_ok {
            out.push_str(&rest[..prefix_end]);
            rest = &rest[prefix_end..];
            continue;
        }
        out.push_str(&rest[..prefix_end]);
        out.push_str("[REDACTED]");
        let after = &rest[prefix_end..];
        let val_len = after
            .bytes()
            .take_while(|&b| !b.is_ascii_whitespace() && !matches!(b, b'&' | b'"' | b'\'' | b',' | b')' | b'}'))
            .count();
        rest = &after[val_len..];
    }
    out.push_str(rest);
    out
}

fn redact_json_token(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = find_ascii_case_insensitive(rest, "\"token\"") {
        let after_key = pos + "\"token\"".len();
        let tail = &rest[after_key..];
        let trimmed = tail.trim_start();
        if let Some(after_colon) = trimmed.strip_prefix(':') {
            let after_colon_ws = after_colon.trim_start();
            if let Some(val_start) = after_colon_ws.strip_prefix('"')
                && let Some(end_quote) = val_start.find('"')
            {
                let consumed_before_val = rest.len() - val_start.len();
                out.push_str(&rest[..consumed_before_val]);
                out.push_str("[REDACTED]");
                rest = &val_start[end_quote..];
                continue;
            }
        }
        out.push_str(&rest[..after_key]);
        rest = tail;
    }
    out.push_str(rest);
    out
}

fn redact_header_secret(input: &str, header_prefix_lower: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = find_ascii_case_insensitive(rest, header_prefix_lower) {
        let prefix_end = pos + header_prefix_lower.len();
        out.push_str(&rest[..prefix_end]);
        let after = &rest[prefix_end..];
        let ws_len = after.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
        out.push_str(&after[..ws_len]);
        out.push_str("[REDACTED]");
        let val_tail = &after[ws_len..];
        let val_len = val_tail
            .bytes()
            .take_while(|&b| !b.is_ascii_whitespace() && !matches!(b, b'"' | b'\'' | b',' | b';' | b'}'))
            .count();
        rest = &val_tail[val_len..];
    }
    out.push_str(rest);
    out
}

fn find_ascii_case_insensitive(haystack: &str, needle_lower: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() || n.len() > h.len() {
        return None;
    }
    for i in 0..=(h.len() - n.len()) {
        if h[i..i + n.len()]
            .iter()
            .zip(n.iter())
            .all(|(&a, &b)| a.to_ascii_lowercase() == b)
        {
            return Some(i);
        }
    }
    None
}
