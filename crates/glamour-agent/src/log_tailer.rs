//! Real-time `game/citadel/console.log` parser and dedicated-thread tailer.
//!
//! Detects the exact unconditional `tier0.dll!Msg` lines verified in Deadlock build 6899:
//! - `Lobby <lobby_id> for Match <match_id> created` (fires BEFORE map load / hero precache!)
//! - `CCitadelClientGCSystem::ConnectToAddress( <sdr_addr> )`
//! - `OnGameStateChanged: <StateName> (<state_id>)`
//! - `Loading map "dl_hideout"` / `[Client] Map: "dl_hideout"`
//! - `Lobby <lobby_id> for Match <match_id> destroyed`
//!
//! Security & reliability invariants (AGT-H1, AGT-H2, AGT-M9):
//! - Reads raw bytes via bounded `read_until(b'\n')` (64 KiB cap) + `from_utf8_lossy` so invalid
//!   UTF-8 never wedges the tailer and partial flushes are never dropped or half-parsed.
//! - Tracks file identity `(dev, ino)` on Unix (and creation time on Windows) to catch log
//!   rotations even when the new file grows past the previous offset.
//! - Runs blocking file I/O on a dedicated OS thread rather than Tokio worker threads.
//! - Anchors all lifecycle patterns after optional `MM/DD HH:MM:SS` timestamp and allowlisted
//!   Source 2 engine channel tags so in-game chat (`[All]`, `[Team]`, `Say:`) cannot spoof events.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::mpsc;

const MAX_CONSOLE_LINE_BYTES: usize = 64 * 1024;
const TAILER_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Source 2 engine channel prefixes allowed to emit lifecycle lines (never chat channels like
/// `[All]` or `[Team]`).
const ALLOWED_ENGINE_CHANNELS: &[&str] = &[
    "client",
    "server",
    "gcclient",
    "hoststatemanager",
    "engineservicemgr",
    "networking",
    "signonstate",
    "citadel",
    "steamnetsockets",
    "general",
    "console",
    "engine",
    "developer",
    "steam",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchLifecycleEvent {
    MatchFound { lobby_id: String, match_id: String },
    ConnectingToServer { address: String },
    ServerConnected { address: String, is_local: bool },
    LocalServerSpawned { map_name: String },
    MapLoading { map_name: String },
    GameStateChanged { state_name: String, state_id: i32 },
    ReturnedToHideout,
    MatchEnded { lobby_id: String, match_id: String },
}

/// Strips an optional `MM/DD HH:MM:SS ` timestamp prefix (as written by Source 2 `-condebug`).
fn strip_console_timestamp(s: &str) -> &str {
    let b = s.as_bytes();
    if b.len() >= 15
        && b[0].is_ascii_digit()
        && b[1].is_ascii_digit()
        && b[2] == b'/'
        && b[3].is_ascii_digit()
        && b[4].is_ascii_digit()
        && b[5] == b' '
        && b[6].is_ascii_digit()
        && b[7].is_ascii_digit()
        && b[8] == b':'
        && b[9].is_ascii_digit()
        && b[10].is_ascii_digit()
        && b[11] == b':'
        && b[12].is_ascii_digit()
        && b[13].is_ascii_digit()
        && b[14].is_ascii_whitespace()
    {
        return s[15..].trim_start();
    }
    s
}

/// Parses an optional leading `[Channel]` tag. Returns:
/// - `Some((Some(lower_channel), rest))` if an allowlisted Source 2 engine channel tag was stripped,
/// - `Some((None, s))` if no leading `[...]` tag was present,
/// - `None` if a non-engine bracket tag (e.g. `[All]`, `[Team]`, `[Player]`) was present.
fn strip_allowlisted_channel(s: &str) -> Option<(Option<String>, &str)> {
    let Some(after_open) = s.strip_prefix('[') else {
        return Some((None, s));
    };
    let close_idx = after_open.find(']')?;
    let tag = after_open[..close_idx].trim();
    if tag.is_empty() {
        return None;
    }
    let lower = tag.to_ascii_lowercase();
    if !ALLOWED_ENGINE_CHANNELS.contains(&lower.as_str()) {
        return None;
    }
    let rest = after_open[close_idx + 1..].trim_start();
    Some((Some(lower), rest))
}

fn is_local_server_address(addr: &str) -> bool {
    let lower = addr.to_ascii_lowercase();
    lower.starts_with("127.0.0.1")
        || lower.starts_with("localhost")
        || lower.starts_with("[::1]")
        || lower == "::1"
        || lower.starts_with("::1:")
}

/// Parses a single `console.log` line into a `MatchLifecycleEvent`, if relevant.
///
/// Strictly anchors patterns after optional timestamp and allowlisted engine channel tags so
/// player chat lines cannot spoof match lifecycle transitions.
pub fn parse_console_line(raw: &str) -> Option<MatchLifecycleEvent> {
    let line = raw.trim();
    if line.is_empty() {
        return None;
    }
    let after_ts = strip_console_timestamp(line);
    let (channel, body) = strip_allowlisted_channel(after_ts)?;
    if body.is_empty() {
        return None;
    }

    // 1. "Lobby <lid> for Match <mid> created" / "destroyed"
    if let Some(rest) = body.strip_prefix("Lobby ") {
        let parts: Vec<&str> = rest.split_whitespace().collect();
        if parts.len() == 5 && parts[1] == "for" && parts[2] == "Match" {
            let lobby_id = parts[0];
            let match_id = parts[3];
            let verb = parts[4].trim_end_matches('.');
            if !lobby_id.is_empty()
                && !match_id.is_empty()
                && lobby_id.bytes().all(|b| b.is_ascii_digit())
                && match_id.bytes().all(|b| b.is_ascii_digit())
                && !(lobby_id == "0" && match_id == "0")
            {
                if verb == "created" {
                    return Some(MatchLifecycleEvent::MatchFound {
                        lobby_id: lobby_id.to_string(),
                        match_id: match_id.to_string(),
                    });
                } else if verb == "destroyed" {
                    return Some(MatchLifecycleEvent::MatchEnded {
                        lobby_id: lobby_id.to_string(),
                        match_id: match_id.to_string(),
                    });
                }
            }
        }
    }

    // 2. "CCitadelClientGCSystem::ConnectToAddress( =[A:1:...] )"
    if let Some(rest) = body.strip_prefix("CCitadelClientGCSystem::ConnectToAddress(")
        && let Some(end) = rest.find(')')
    {
        let addr = rest[..end].trim();
        if !addr.is_empty() {
            return Some(MatchLifecycleEvent::ConnectingToServer {
                address: addr.to_string(),
            });
        }
    }

    // 3. "OnGameStateChanged: HeroSelection (3)"
    if let Some(rest) = body.strip_prefix("OnGameStateChanged:") {
        let rest = rest.trim();
        if let Some((name, paren)) = rest.split_once('(')
            && let Some(id_str) = paren.strip_suffix(')')
            && let Ok(state_id) = id_str.trim().parse::<i32>()
        {
            return Some(MatchLifecycleEvent::GameStateChanged {
                state_name: name.trim().to_string(),
                state_id,
            });
        }
    }

    // 4. `Loading map "<name>"` (dl_hideout emits ReturnedToHideout; other maps emit MapLoading)
    if let Some(rest) = body.strip_prefix("Loading map \"")
        && let Some(end) = rest.find('"')
        && rest[end + 1..].trim().is_empty()
    {
        let map_name = rest[..end].trim();
        if map_name == "dl_hideout" {
            return Some(MatchLifecycleEvent::ReturnedToHideout);
        }
        if !map_name.is_empty() && !map_name.contains(char::is_whitespace) {
            return Some(MatchLifecycleEvent::MapLoading {
                map_name: map_name.to_string(),
            });
        }
    }

    // 5. `[Client] Map: "<name>"` (fires on remote matches e.g. `"start"` and local maps)
    if channel.as_deref() == Some("client")
        && let Some(rest) = body.strip_prefix("Map: \"")
        && let Some(end) = rest.find('"')
        && rest[end + 1..].trim().is_empty()
    {
        let map_name = rest[..end].trim();
        if map_name == "dl_hideout" {
            return Some(MatchLifecycleEvent::ReturnedToHideout);
        }
        if !map_name.is_empty() && !map_name.contains(char::is_whitespace) {
            return Some(MatchLifecycleEvent::MapLoading {
                map_name: map_name.to_string(),
            });
        }
    }

    // 6. `[Server] SV:  Spawn Server: <name>` (only emitted by local listen server: solo Hideout/Sandbox)
    if matches!(channel.as_deref(), None | Some("server")) {
        let (has_sv_prefix, sv_body) = match body.strip_prefix("SV:") {
            Some(after) => (true, after.trim_start()),
            None => (false, body),
        };
        if (channel.as_deref() == Some("server") || has_sv_prefix)
            && let Some(raw_map) = sv_body.strip_prefix("Spawn Server:")
        {
            let map_name = raw_map.trim();
            if !map_name.is_empty()
                && map_name != "<empty>"
                && !map_name.contains(char::is_whitespace)
            {
                return Some(MatchLifecycleEvent::LocalServerSpawned {
                    map_name: map_name.to_string(),
                });
            }
        }
    }

    // 7. `[Client] CL:  Connected to '<addr>'` (distinguishes local `127.0.0.1`/`[::1]` vs remote SDR)
    if matches!(channel.as_deref(), None | Some("client")) {
        let (has_cl_prefix, cl_body) = match body.strip_prefix("CL:") {
            Some(after) => (true, after.trim_start()),
            None => (false, body),
        };
        if (channel.as_deref() == Some("client") || has_cl_prefix)
            && let Some(rest) = cl_body.strip_prefix("Connected to '")
            && let Some(end) = rest.find('\'')
            && rest[end + 1..].trim().is_empty()
        {
            let addr = rest[..end].trim();
            if !addr.is_empty() && !addr.starts_with("loopback") {
                let is_local = is_local_server_address(addr);
                return Some(MatchLifecycleEvent::ServerConnected {
                    address: addr.to_string(),
                    is_local,
                });
            }
        }
    }

    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(not(unix))]
    created_nanos: Option<u128>,
}

fn file_identity(meta: &std::fs::Metadata) -> FileIdentity {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        FileIdentity {
            dev: meta.dev(),
            ino: meta.ino(),
        }
    }
    #[cfg(not(unix))]
    {
        let created_nanos = meta
            .created()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos());
        FileIdentity { created_nanos }
    }
}

struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn run_console_tailer_thread(
    console_log_path: PathBuf,
    tx: mpsc::UnboundedSender<MatchLifecycleEvent>,
    stop: Arc<AtomicBool>,
) {
    let mut offset: u64 = 0;
    let mut last_id: Option<FileIdentity> = None;
    let mut discard_until_newline = false;

    if let Ok(meta) = std::fs::metadata(&console_log_path) {
        offset = meta.len();
        last_id = Some(file_identity(&meta));
    }

    while !stop.load(Ordering::Acquire) && !tx.is_closed() {
        std::thread::sleep(TAILER_POLL_INTERVAL);
        if stop.load(Ordering::Acquire) || tx.is_closed() {
            break;
        }
        if !poll_console_log_once(
            &console_log_path,
            &mut offset,
            &mut last_id,
            &mut discard_until_newline,
            &tx,
        ) {
            break;
        }
    }
}

fn poll_console_log_once(
    console_log_path: &Path,
    offset: &mut u64,
    last_id: &mut Option<FileIdentity>,
    discard_until_newline: &mut bool,
    tx: &mpsc::UnboundedSender<MatchLifecycleEvent>,
) -> bool {
    let mut f = match File::open(console_log_path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            *offset = 0;
            *last_id = None;
            *discard_until_newline = false;
            return true;
        }
        Err(_) => return true,
    };
    let Ok(meta) = f.metadata() else {
        return true;
    };

    let cur_id = file_identity(&meta);
    let len = meta.len();
    if last_id.is_some_and(|prev| prev != cur_id) || len < *offset {
        // Deadlock rotated or truncated console.log on new launch.
        *offset = 0;
        *discard_until_newline = false;
    }
    *last_id = Some(cur_id);

    if len == *offset {
        return true;
    }

    if f.seek(SeekFrom::Start(*offset)).is_err() {
        return true;
    }

    let mut reader = BufReader::new(f);
    let mut raw_buf: Vec<u8> = Vec::with_capacity(512);
    loop {
        raw_buf.clear();
        let read_res = (&mut reader)
            .take((MAX_CONSOLE_LINE_BYTES as u64) + 1)
            .read_until(b'\n', &mut raw_buf);
        let Ok(n) = read_res else {
            break;
        };
        if n == 0 {
            break;
        }

        let complete_line = raw_buf.ends_with(b"\n");
        if *discard_until_newline {
            *offset = offset.saturating_add(n as u64);
            if complete_line {
                *discard_until_newline = false;
            }
            continue;
        }

        if !complete_line {
            if n > MAX_CONSOLE_LINE_BYTES {
                // Oversized line without newline: skip remainder until next '\n'.
                *offset = offset.saturating_add(n as u64);
                *discard_until_newline = true;
                continue;
            }
            // Partial flush at EOF: wait for the next poll without advancing `offset`.
            break;
        }

        *offset = offset.saturating_add(n as u64);
        let line_str = String::from_utf8_lossy(&raw_buf);
        if let Some(ev) = parse_console_line(&line_str)
            && tx.send(ev).is_err()
        {
            return false;
        }
    }

    true
}

/// Spawns a dedicated OS-thread tailer polling `console_log_path` every 25 ms,
/// handling file creation, inode rotation, truncation, non-UTF8 bytes, and partial flushes
/// cleanly without blocking Tokio async worker threads.
///
/// Aborting or dropping the returned `JoinHandle` cleanly stops the background OS thread.
pub fn spawn_console_tailer(
    console_log_path: PathBuf,
    tx: mpsc::UnboundedSender<MatchLifecycleEvent>,
) -> tokio::task::JoinHandle<()> {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = Arc::clone(&stop);
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();

    let spawn_res = std::thread::Builder::new()
        .name("glamour-log-tailer".into())
        .spawn(move || {
            run_console_tailer_thread(console_log_path, tx, stop_thread);
            let _ = done_tx.send(());
        });

    if let Err(e) = spawn_res {
        eprintln!("[glamour-tailer] failed to spawn OS tailer thread: {e}");
    }

    tokio::spawn(async move {
        let _guard = StopOnDrop(stop);
        let _ = done_rx.await;
    })
}
