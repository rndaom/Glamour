//! Real-time `game/citadel/console.log` parser and async tailer.
//!
//! Detects the exact unconditional `tier0.dll!Msg` lines verified in Deadlock build 6899:
//! - `Lobby <lobby_id> for Match <match_id> created` (fires BEFORE map load / hero precache!)
//! - `CCitadelClientGCSystem::ConnectToAddress( <sdr_addr> )`
//! - `OnGameStateChanged: <StateName> (<state_id>)`
//! - `Loading map "dl_hideout"`
//! - `Lobby <lobby_id> for Match <match_id> destroyed`

use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::PathBuf;
use std::time::Duration;

use tokio::sync::mpsc;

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

/// Parses a single `console.log` line into a `MatchLifecycleEvent`, if relevant.
pub fn parse_console_line(raw: &str) -> Option<MatchLifecycleEvent> {
    let line = raw.trim();
    if line.is_empty() {
        return None;
    }

    // 1. "Lobby <lid> for Match <mid> created" / "destroyed"
    if let Some(idx) = line.find("Lobby ") {
        let rest = &line[idx + "Lobby ".len()..];
        let parts: Vec<&str> = rest.split_whitespace().collect();
        if parts.len() >= 5 && parts[1] == "for" && parts[2] == "Match" {
            let lobby_id = parts[0];
            let match_id = parts[3];
            let verb = parts[4].trim_end_matches('.');
            if lobby_id.chars().all(|c| c.is_ascii_digit())
                && match_id.chars().all(|c| c.is_ascii_digit())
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
    if let Some(idx) = line.find("CCitadelClientGCSystem::ConnectToAddress(") {
        let rest = &line[idx + "CCitadelClientGCSystem::ConnectToAddress(".len()..];
        if let Some(end) = rest.find(')') {
            let addr = rest[..end].trim();
            if !addr.is_empty() {
                return Some(MatchLifecycleEvent::ConnectingToServer {
                    address: addr.to_string(),
                });
            }
        }
    }

    // 3. "OnGameStateChanged: HeroSelection (3)"
    if let Some(idx) = line.find("OnGameStateChanged:") {
        let rest = line[idx + "OnGameStateChanged:".len()..].trim();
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

    // 4. `Loading map "<name>"` (dl_hideout preserves ReturnedToHideout; other maps emit MapLoading)
    if let Some(idx) = line.find("Loading map \"") {
        let rest = &line[idx + "Loading map \"".len()..];
        if let Some(end) = rest.find('"') {
            let map_name = rest[..end].trim();
            if map_name == "dl_hideout" {
                return Some(MatchLifecycleEvent::ReturnedToHideout);
            }
            if !map_name.is_empty() {
                return Some(MatchLifecycleEvent::MapLoading {
                    map_name: map_name.to_string(),
                });
            }
        }
    }

    // 5. `[Client] Map: "<name>"` (fires on remote matches e.g. `"start"` and local maps)
    if let Some(idx) = line.find("[Client] Map: \"") {
        let rest = &line[idx + "[Client] Map: \"".len()..];
        if let Some(end) = rest.find('"') {
            let map_name = rest[..end].trim();
            if !map_name.is_empty() {
                return Some(MatchLifecycleEvent::MapLoading {
                    map_name: map_name.to_string(),
                });
            }
        }
    }

    // 6. `[Server] SV:  Spawn Server: <name>` (only emitted by local listen server: solo Hideout/Sandbox)
    if let Some(idx) = line.find("Spawn Server:") {
        let map_name = line[idx + "Spawn Server:".len()..].trim();
        if !map_name.is_empty() && map_name != "<empty>" {
            return Some(MatchLifecycleEvent::LocalServerSpawned {
                map_name: map_name.to_string(),
            });
        }
    }

    // 7. `[Client] CL:  Connected to '<addr>'` (distinguishes local `127.0.0.1` vs remote SDR `=[A:1:...]`)
    if let Some(idx) = line.find("Connected to '") {
        let rest = &line[idx + "Connected to '".len()..];
        if let Some(end) = rest.find('\'') {
            let addr = rest[..end].trim();
            if !addr.is_empty() && !addr.starts_with("loopback") {
                let is_local = addr.starts_with("127.0.0.1") || addr.starts_with("localhost");
                return Some(MatchLifecycleEvent::ServerConnected {
                    address: addr.to_string(),
                    is_local,
                });
            }
        }
    }

    None
}

/// Spawns a lightweight background task tailing `console_log_path` every 25 ms,
/// handling file creation and truncation cleanly across Deadlock launches.
pub fn spawn_console_tailer(
    console_log_path: PathBuf,
    tx: mpsc::UnboundedSender<MatchLifecycleEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut offset: u64 = std::fs::metadata(&console_log_path)
            .map(|m| m.len())
            .unwrap_or(0);

        let mut interval = tokio::time::interval(Duration::from_millis(25));
        loop {
            interval.tick().await;
            let Ok(meta) = std::fs::metadata(&console_log_path) else {
                offset = 0;
                continue;
            };
            let len = meta.len();
            if len < offset {
                // Deadlock truncated console.log on new launch.
                offset = 0;
            }
            if len == offset {
                continue;
            }
            if let Ok(mut f) = std::fs::File::open(&console_log_path)
                && f.seek(SeekFrom::Start(offset)).is_ok()
            {
                let mut reader = BufReader::new(f);
                let mut line = String::new();
                while let Ok(n) = reader.read_line(&mut line) {
                    if n == 0 {
                        break;
                    }
                    offset += n as u64;
                    if let Some(ev) = parse_console_line(&line)
                        && tx.send(ev).is_err()
                    {
                        return;
                    }
                    line.clear();
                }
            }
        }
    })
}
