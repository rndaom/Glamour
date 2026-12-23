pub mod bridge_http;
pub mod config;
pub mod doctor;
pub mod engine;
pub mod identity;
pub mod library;
pub mod log_tailer;
pub mod sync_client;

use std::collections::BTreeMap;
use std::path::Path;

use glamour_vrf::vrf::VrfResource;
use thiserror::Error;

pub const DEFAULT_PANORAMA_BRIDGE_URL: &str = "https://glamour.rndaom.com/bridge.html";

/// Resolves the HTTPS `bridge.html` URL for Deadlock's `CitadelHTMLPanel`:
/// 1. Explicit `--bridge-url` / `GLAMOUR_BRIDGE_URL` override when set.
/// 2. `<server_url>/bridge.html` when `server_url` is an `https://` sync Worker URL.
/// 3. Fallback to [`DEFAULT_PANORAMA_BRIDGE_URL`].
pub fn derive_panorama_bridge_url(explicit: Option<&str>, server_url: &str) -> String {
    if let Some(url) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return url.to_string();
    }
    let srv = server_url.trim().trim_end_matches('/');
    if srv.starts_with("https://") {
        return format!("{srv}/bridge.html");
    }
    DEFAULT_PANORAMA_BRIDGE_URL.to_string()
}

/// Loads compiled Panorama UI assets (`.vxml_c`, `.vcss_c`, `.vjs_c`) from `dir` for inline
/// embedding in `pak01_dir.vpk`, safely patching `__GLAMOUR_PORT__` and `__GLAMOUR_TOKEN__`
/// inside `.vjs_c` VRF `DATA` blocks without corrupting the binary VRF header or `RED2` block.
pub fn load_panorama_files(
    dir: &Path,
    bridge_port: u16,
    token: &str,
) -> BTreeMap<String, Vec<u8>> {
    load_panorama_files_with_bridge(dir, bridge_port, token, None)
}

const MAX_PANORAMA_WALK_DEPTH: usize = 16;

fn js_string_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            c if (c as u32) < 0x20 || c == '\u{2028}' || c == '\u{2029}' => {
                use std::fmt::Write;
                let _ = write!(&mut out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

fn validate_panorama_bridge_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = reqwest::Url::parse(trimmed).ok()?;
    match parsed.scheme() {
        "https" => Some(parsed.as_str().to_string()),
        "http" => {
            let host = parsed.host_str()?.to_ascii_lowercase();
            if matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1" | "[::1]") {
                Some(parsed.as_str().to_string())
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Like [`load_panorama_files`], optionally overriding the HTTPS `bridge.html` URL inside
/// `glamour_config.vjs_c` (for local HTTPS tunnel testing or custom hosting).
pub fn load_panorama_files_with_bridge(
    dir: &Path,
    bridge_port: u16,
    token: &str,
    bridge_url_override: Option<&str>,
) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    collect_dir_recursive(dir, dir, 0, &mut out);
    let port_str = bridge_port.to_string();
    let safe_token = js_string_escape(token);
    let safe_bridge_url = bridge_url_override.and_then(|raw| {
        let valid = validate_panorama_bridge_url(raw);
        if valid.is_none() {
            eprintln!(
                "[glamour-panorama] ignoring invalid bridge URL override: {:?}",
                raw.chars().take(64).collect::<String>()
            );
        }
        valid.map(|u| js_string_escape(&u))
    });

    let patch_text = |text: &str| -> Option<String> {
        let needs_patch = text.contains("__GLAMOUR_PORT__")
            || text.contains("__GLAMOUR_TOKEN__")
            || (safe_bridge_url.is_some() && text.contains(DEFAULT_PANORAMA_BRIDGE_URL));
        if !needs_patch {
            return None;
        }
        let mut patched = text
            .replace("__GLAMOUR_PORT__", &port_str)
            .replace("__GLAMOUR_TOKEN__", &safe_token);
        if let Some(ref url) = safe_bridge_url {
            patched = patched.replace(DEFAULT_PANORAMA_BRIDGE_URL, url);
        }
        Some(patched)
    };

    for (path, bytes) in out.iter_mut() {
        if path.ends_with(".vjs_c") || path.ends_with(".vts_c") {
            match VrfResource::parse(bytes) {
                Ok(mut vrf) => {
                    let mut changed = false;
                    for blk in &mut vrf.blocks {
                        if &blk.tag == b"DATA"
                            && let Ok(text) = std::str::from_utf8(&blk.data)
                            && let Some(patched) = patch_text(text)
                        {
                            blk.data = patched.into_bytes();
                            changed = true;
                        }
                    }
                    if changed {
                        match vrf.serialize() {
                            Ok(rebuilt) => *bytes = rebuilt,
                            Err(e) => eprintln!(
                                "[glamour-panorama] warning: failed to re-serialize patched {path}: {e}"
                            ),
                        }
                    }
                }
                Err(e) => {
                    eprintln!("[glamour-panorama] warning: failed to parse VRF {path}: {e}");
                }
            }
        } else if let Ok(text) = std::str::from_utf8(bytes)
            && let Some(patched) = patch_text(text)
        {
            *bytes = patched.into_bytes();
        }
    }
    out
}

fn collect_dir_recursive(
    root: &Path,
    cur: &Path,
    depth: usize,
    out: &mut BTreeMap<String, Vec<u8>>,
) {
    if depth > MAX_PANORAMA_WALK_DEPTH {
        eprintln!(
            "[glamour-panorama] warning: max recursion depth ({MAX_PANORAMA_WALK_DEPTH}) reached at {}",
            cur.display()
        );
        return;
    }
    let Ok(entries) = std::fs::read_dir(cur) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            collect_dir_recursive(root, &path, depth + 1, out);
        } else if ft.is_file()
            && let Ok(rel) = path.strip_prefix(root)
            && let Ok(bytes) = std::fs::read(&path)
        {
            let key = rel.to_string_lossy().replace('\\', "/");
            out.insert(key, bytes);
        }
    }
}

#[derive(Debug, Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("VRF error: {0}")]
    Vrf(#[from] glamour_vrf::Error),
    #[error("VFS error: {0}")]
    Vfs(#[from] glamour_vfs::Error),
    #[error("Safety error: {0}")]
    Safety(#[from] glamour_safety::Error),
    #[error("invalid config: {0}")]
    InvalidConfig(String),
}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use glamour_vrf::vpk::VpkArchive;

    use crate::bridge_http::start_bridge_server;
    use crate::config::{HeroModDescriptor, PeerStateWire, UiCommand};
    use crate::engine::GlamourEngine;
    use crate::identity::{DeviceIdentity, random_session_token};
    use crate::log_tailer::{MatchLifecycleEvent, parse_console_line};
    use crate::sync_client::SyncClient;
    fn require_fixtures() -> bool {
        std::env::var("GLAMOUR_REQUIRE_FIXTURES").as_deref() == Ok("1")
    }

    fn discover_stock_vpk_path() -> Option<std::path::PathBuf> {
        if require_fixtures() {
            Some(glamour_vrf::env_test_vpk_path("GLAMOUR_TEST_STOCK_VPK")
                .expect("missing GLAMOUR_TEST_STOCK_VPK"))
        } else {
            glamour_vrf::discover_stock_vpk_path()
        }
    }

    fn env_test_vpk_path(var: &str) -> Option<std::path::PathBuf> {
        let path = glamour_vrf::env_test_vpk_path(var);
        if path.is_none() {
            eprintln!("Skipping optional fixture {var}");
        }
        path
    }

    #[test]
    fn ed25519_identity_sign_and_verify() {
        let tmp = std::env::temp_dir().join(format!("glamour_id_{}.key", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let id1 = DeviceIdentity::load_or_create(&tmp).unwrap();
        let id2 = DeviceIdentity::load_or_create(&tmp).unwrap();
        let _ = std::fs::remove_file(&tmp);

        assert_eq!(id1.device_id, id2.device_id);
        assert_eq!(id1.pub_key_hex, id2.pub_key_hex);
        let (ts, sig) = id1.sign_request("join", "deadbeef");
        assert!(DeviceIdentity::verify_signature(
            &id1.pub_key_hex,
            ts,
            "join",
            "deadbeef",
            &sig
        ));
        assert!(!DeviceIdentity::verify_signature(
            &id1.pub_key_hex,
            ts,
            "join",
            "tampered",
            &sig
        ));
    }

    #[test]
    fn console_log_parser_matches_deadlock_6899_lines() {
        assert_eq!(
            parse_console_line("12/08 10:00:01 Lobby 29834712345 for Match 987654321 created"),
            Some(MatchLifecycleEvent::MatchFound {
                lobby_id: "29834712345".into(),
                match_id: "987654321".into(),
            })
        );
        assert_eq!(
            parse_console_line("CCitadelClientGCSystem::ConnectToAddress( =[A:1:2973736990:52881] )"),
            Some(MatchLifecycleEvent::ConnectingToServer {
                address: "=[A:1:2973736990:52881]".into(),
            })
        );
        assert_eq!(
            parse_console_line("OnGameStateChanged: PreGameWait (6)"),
            Some(MatchLifecycleEvent::GameStateChanged {
                state_name: "PreGameWait".into(),
                state_id: 6,
            })
        );
        assert_eq!(
            parse_console_line("12/07 21:16:12 Loading map \"dl_hideout\""),
            Some(MatchLifecycleEvent::ReturnedToHideout)
        );
        assert_eq!(
            parse_console_line("Lobby 29834712345 for Match 987654321 destroyed"),
            Some(MatchLifecycleEvent::MatchEnded {
                lobby_id: "29834712345".into(),
                match_id: "987654321".into(),
            })
        );
        assert_eq!(
            parse_console_line("12/08 17:36:36 Loading map \"new_player_basics\""),
            Some(MatchLifecycleEvent::MapLoading {
                map_name: "new_player_basics".into(),
            })
        );
        assert_eq!(
            parse_console_line("12/08 17:42:35 [Client] Map: \"start\""),
            Some(MatchLifecycleEvent::MapLoading {
                map_name: "start".into(),
            })
        );
        assert_eq!(
            parse_console_line("12/08 17:35:44 [Server] SV:  Spawn Server: dl_hideout"),
            Some(MatchLifecycleEvent::LocalServerSpawned {
                map_name: "dl_hideout".into(),
            })
        );
        assert_eq!(
            parse_console_line("12/08 17:35:41 [Server] SV:  Spawn Server: <empty>"),
            None
        );
        assert_eq!(
            parse_console_line("12/08 17:35:44 [Client] CL:  Connected to '127.0.0.1:27015'"),
            Some(MatchLifecycleEvent::ServerConnected {
                address: "127.0.0.1:27015".into(),
                is_local: true,
            })
        );
        assert_eq!(
            parse_console_line("12/08 17:42:34 [Client] CL:  Connected to '=[A:1:83559427:52896]'"),
            Some(MatchLifecycleEvent::ServerConnected {
                address: "=[A:1:83559427:52896]".into(),
                is_local: false,
            })
        );
        assert_eq!(
            parse_console_line("12/08 17:35:41 [Client] CL:  Connected to 'loopback:1'"),
            None
        );
    }

    #[tokio::test]
    async fn full_46_hero_engine_solo_switcher_peer_sync_and_bridge_http() {
        let (Some(stock_path), Some(calico_path)) = (
            discover_stock_vpk_path(),
            env_test_vpk_path("GLAMOUR_TEST_SKIN_VPK"),
        ) else {
            return;
        };
        let base = std::env::temp_dir().join(format!("glamour_agent_e2e_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let addons_dir = base.join("addons");
        let library_dir = base.join("library");
        let cache_dir = base.join("cache");
        let cfg_path = base.join("settings.json");
        std::fs::create_dir_all(&addons_dir).unwrap();
        std::fs::create_dir_all(&library_dir).unwrap();
        // Put Swedish Calico into library/ (solo multi-skin library!)
        std::fs::copy(&calico_path, library_dir.join("swedish_calico.vpk")).unwrap();

        let stock = Arc::new(VpkArchive::open(stock_path).unwrap());
        let id = DeviceIdentity::generate();

        let t0 = Instant::now();
        let engine = GlamourEngine::initialize(
            id,
            Arc::clone(&stock),
            &addons_dir,
            &library_dir,
            cfg_path,
            cache_dir,
            BTreeMap::new(),
            false,
        )
        .unwrap();
        println!(
            "[DIAG] Full 46-hero GlamourEngine initialized in {:.2}s ({} virtual chunks)",
            t0.elapsed().as_secs_f32(),
            engine.bank.chunks.len()
        );
        assert!(engine.bank.chunks.len() >= 40);

        // Verify Swedish Calico was auto-detected in library/ and passed safety checks!
        let snap = engine.snapshot();
        let nano_entry = snap
            .local_heroes
            .iter()
            .find(|h| h.slug == "nano")
            .unwrap();
        assert_eq!(nano_entry.installed_mods.len(), 1);
        assert!(nano_entry.installed_mods[0].safety_ok);

        // Test Solo Live Switcher via local Bridge HTTP server!
        let token = random_session_token();
        let sync_client = SyncClient::new(Arc::clone(&engine));
        let (addr, server_handle) =
            start_bridge_server(Arc::clone(&engine), sync_client, token.clone(), 0)
                .await
                .unwrap();

        let http = reqwest::Client::new();
        // Unauthorized request -> 401
        let unauth = http
            .get(format!("http://{addr}/api/state"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

        // Authorized state request -> 200 with PNA header
        let auth = http
            .get(format!("http://{addr}/api/state?token={token}"))
            .send()
            .await
            .unwrap();
        assert_eq!(auth.status(), reqwest::StatusCode::OK);
        assert_eq!(
            auth.headers()
                .get("access-control-allow-private-network")
                .and_then(|v| v.to_str().ok()),
            Some("true")
        );

        // Switch Calico to vanilla via Bridge POST /api/cmd
        let switch_resp = http
            .post(format!("http://{addr}/api/cmd?token={token}"))
            .json(&UiCommand::SelectLocalMod {
                hero_slug: "nano".into(),
                mod_id: None,
                slot: None,
            })
            .send()
            .await
            .unwrap();
        assert_eq!(switch_resp.status(), reqwest::StatusCode::OK);
        let after_snap: crate::config::BridgeStateSnapshot = switch_resp.json().await.unwrap();
        let nano_after = after_snap
            .local_heroes
            .iter()
            .find(|h| h.slug == "nano")
            .unwrap();
        assert_eq!(nano_after.active_mod_id, None);
        assert_eq!(nano_after.active_skin_mod_id, None);
        assert_eq!(nano_after.active_audio_mod_id, None);
        assert_eq!(
            nano_after.portrait_image.as_deref(),
            Some("s2r://panorama/images/heroes/nano_card_psd.vtex")
        );

        // Simulate Peer Match Sync (peer with NSFW mod gets blocked by default Hide NSFW!)
        let _wait = engine.on_match_found("555555".into());
        let mut peer_mods = BTreeMap::new();
        peer_mods.insert(
            "nano".into(),
            HeroModDescriptor {
                hero_slug: "nano".into(),
                slice_sha256: "a".repeat(64),
                source: "gamebanana".into(),
                gb_mod_id: Some(999),
                gb_file_id: Some(1),
                download_url: Some("https://example.invalid/nsfw.vpk".into()),
                display_name: "NSFW Skin".into(),
                byte_size: 1024,
                has_visuals: true,
                has_audio: false,
                nsfw: true,
                verified_sfw: false,
                audio_layer: None,
                report_count: None,
            },
        );
        let needed = engine.process_room_state(
            &[PeerStateWire {
                device_id: "peer123456".into(),
                roster_heroes: vec!["nano".into()],
                confirmed_hero: Some("nano".into()),
                mods: peer_mods,
            }],
            Instant::now() + Duration::from_secs(3),
        );
        assert!(needed.is_empty(), "NSFW peer mod must be blocked when hideNsfw=true");
        let match_snap = engine.snapshot();
        assert_eq!(match_snap.match_state.peers[0].status, "Blocked: NSFW");

        // Now simulate a valid SFW peer sending Swedish Calico bytes!
        let sc_bytes = std::fs::read(&calico_path).unwrap();
        let sc_sha = crate::identity::sha256_hex(&sc_bytes);
        let mut sfw_mods = BTreeMap::new();
        sfw_mods.insert(
            "nano".into(),
            HeroModDescriptor {
                hero_slug: "nano".into(),
                slice_sha256: sc_sha.clone(),
                source: "r2".into(),
                gb_mod_id: None,
                gb_file_id: None,
                download_url: None,
                display_name: "Swedish Calico".into(),
                byte_size: sc_bytes.len() as u64,
                has_visuals: true,
                has_audio: false,
                nsfw: false,
                verified_sfw: false,
                audio_layer: None,
                report_count: None,
            },
        );
        // Default Public Safe mode blocks anonymous stranger R2 uploads until trusted or opted in!
        let blocked_stranger = engine.process_room_state(
            &[PeerStateWire {
                device_id: "peer789012".into(),
                roster_heroes: vec!["nano".into()],
                confirmed_hero: Some("nano".into()),
                mods: sfw_mods.clone(),
            }],
            Instant::now() + Duration::from_secs(3),
        );
        assert!(
            blocked_stranger.is_empty(),
            "stranger raw R2 upload must be blocked by default Public Safe tier"
        );
        assert_eq!(
            engine.snapshot().match_state.peers[0].status,
            "Blocked: Unverified Upload"
        );

        // Trusting peer789012 allows their personal Swedish Calico slice to download & load cleanly!
        let trust_effect = engine
            .handle_ui_command(UiCommand::SetPeerOverride {
                peer_id: "peer789012".into(),
                hidden: None,
                muted: None,
                trusted: Some(true),
            })
            .unwrap();
        assert!(
            matches!(trust_effect, crate::engine::UiCommandEffect::FetchTrustedPeers(ref list) if list.len() == 1),
            "trusting an unverified peer must request immediate slice fetch"
        );
        assert!(engine.snapshot().match_state.peers[0].trusted);
        assert_eq!(engine.snapshot().match_state.peers[0].status, "Downloading");
        let needed2 = engine.process_room_state(
            &[PeerStateWire {
                device_id: "peer789012".into(),
                roster_heroes: vec!["nano".into()],
                confirmed_hero: Some("nano".into()),
                mods: sfw_mods,
            }],
            Instant::now() + Duration::from_secs(3),
        );
        assert!(
            needed2.is_empty(),
            "peer slice already queued by FetchTrustedPeers must not re-enqueue duplicate download"
        );
        let ok = engine
            .apply_downloaded_peer_mod("nano", &sc_sha, &sc_bytes)
            .unwrap();
        assert!(ok, "valid Swedish Calico peer mod must pass safety & load cleanly");
        assert_eq!(engine.snapshot().match_state.peers[0].status, "Loaded");
        engine.clear_crash_sentinel();

        server_handle.abort();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn official_hero_names_and_live_ws_audio_swap_without_slot_collision() {
        let (Some(stock_path), Some(ed_path)) = (
            discover_stock_vpk_path(),
            env_test_vpk_path("GLAMOUR_TEST_SFX_VPK"),
        ) else {
            return;
        };
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;

        let base = std::env::temp_dir().join(format!("glamour_ws_audio_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let addons_dir = base.join("addons");
        let library_dir = base.join("library");
        let cache_dir = base.join("cache");
        let cfg_path = base.join("settings.json");
        std::fs::create_dir_all(&addons_dir).unwrap();
        std::fs::create_dir_all(&library_dir).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&ed_path, library_dir.join("ed_edd_n_eddy_sfx.vpk")).unwrap();
        #[cfg(not(unix))]
        std::fs::copy(&ed_path, library_dir.join("ed_edd_n_eddy_sfx.vpk")).unwrap();

        let stock = Arc::new(VpkArchive::open(stock_path).unwrap());
        let engine = GlamourEngine::initialize(
            DeviceIdentity::generate(),
            Arc::clone(&stock),
            &addons_dir,
            &library_dir,
            cfg_path,
            cache_dir,
            BTreeMap::new(),
            false,
        )
        .unwrap();

        // 1. Verify official Deadlock English hero names loaded from localization (not internal slugs).
        let snap = engine.snapshot();
        let name_of = |slug: &str| -> String {
            snap.local_heroes
                .iter()
                .find(|h| h.slug == slug)
                .map(|h| h.display_name.clone())
                .unwrap_or_default()
        };
        assert_eq!(name_of("atlas"), "Abrams");
        assert_eq!(name_of("nano"), "Calico");
        assert_eq!(name_of("chrono"), "Paradox");
        assert_eq!(name_of("inferno"), "Infernus");
        assert_eq!(name_of("orion"), "Grey Talon");
        assert_eq!(name_of("forge"), "McGinnis");
        assert_eq!(name_of("gigawatt"), "Seven");

        // 2. Connect to local Escape-menu bridge WebSocket & verify live push without close/reopen.
        let token = random_session_token();
        let sync_client = SyncClient::new(Arc::clone(&engine));
        let (addr, server_handle) =
            start_bridge_server(Arc::clone(&engine), sync_client, token.clone(), 0)
                .await
                .unwrap();

        let (ws, _) = tokio_tungstenite::connect_async(format!(
            "ws://{addr}/ws?token={token}"
        ))
        .await
        .unwrap();
        let (mut write, mut read) = ws.split();

        // Drain initial state_snapshot sent on WS connect.
        let init_msg = tokio::time::timeout(Duration::from_secs(2), read.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(init_msg.into_text().unwrap().contains("\"state_snapshot\""));

        // Find Ed Edd n Eddy mod id for Abrams (`atlas`) — now humanized to "Ed Edd n Eddy SFX".
        let atlas_entry = snap
            .local_heroes
            .iter()
            .find(|h| h.slug == "atlas")
            .unwrap();
        assert_eq!(
            atlas_entry.portrait_image.as_deref(),
            Some("s2r://panorama/images/heroes/bull_card_psd.vtex")
        );
        let atlas_mod_id = atlas_entry
            .installed_mods
            .iter()
            .find(|m| m.name == "Ed, Edd n Eddy Full SFX Pack")
            .expect("Ed, Edd n Eddy Full SFX Pack must be extracted from addoninfo.txt for atlas")
            .id
            .clone();

        // Send SelectLocalMod (audio slot) over WebSocket -> MUST push BOTH live state_snapshot AND ok cmd_ack!
        let cmd_json = serde_json::to_string(&UiCommand::SelectLocalMod {
            hero_slug: "atlas".into(),
            mod_id: Some(atlas_mod_id.clone()),
            slot: Some("audio".into()),
        })
        .unwrap();
        write.send(Message::Text(cmd_json.into())).await.unwrap();

        let mut saw_snapshot = false;
        let mut saw_ok_ack = false;
        let mut pushed_sound_gen = 0u8;
        for _ in 0..4 {
            let msg = tokio::time::timeout(Duration::from_secs(2), read.next())
                .await
                .expect("timed out waiting for live WS state_snapshot/cmd_ack")
                .unwrap()
                .unwrap();
            let txt = msg.into_text().unwrap();
            let v: serde_json::Value = serde_json::from_str(&txt).unwrap();
            if v["type"] == "state_snapshot" {
                let d = &v["data"];
                pushed_sound_gen = d["soundGen"].as_u64().unwrap() as u8;
                let atlas_active = d["localHeroes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|h| h["slug"] == "atlas")
                    .unwrap()["activeModId"]
                    .as_str()
                    .map(str::to_string);
                assert_eq!(atlas_active.as_deref(), Some(atlas_mod_id.as_str()));
                saw_snapshot = true;
            } else if v["type"] == "cmd_ack" {
                assert_eq!(v["ok"], true, "select_local_mod must succeed, got: {v}");
                saw_ok_ack = true;
            }
            if saw_snapshot && saw_ok_ack {
                break;
            }
        }
        assert!(saw_snapshot, "WS must push live state_snapshot immediately on click");
        assert!(saw_ok_ack, "WS must send cmd_ack ok=true");
        assert_eq!(pushed_sound_gen, 1, "selecting audio mod must bump soundGen to 1");

        // 3. Verify VirtualVpkBank actually serves Ed Edd n Eddy bytes (NOT vanilla!) on r1!
        let (atlas_chunk_idx, atlas_chunk) = engine
            .bank
            .chunks
            .iter()
            .enumerate()
            .find(|(_, c)| c.slug == "atlas")
            .unwrap();
        let plan = engine.sound_plans.get("atlas").unwrap();
        let ed_vpk = VpkArchive::open(&ed_path).unwrap();
        let (expected_stock_logical, expected_stem) = plan
            .stock_to_slot_stem
            .iter()
            .find(|(stock_l, _)| ed_vpk.contains(&format!("{stock_l}_c")))
            .expect("expected at least one Abrams sound overridden by Ed Edd n Eddy");
        let slot_path = format!("sounds/glamour/atlas/r1/{expected_stem}_c");
        let slot = atlas_chunk
            .slots
            .iter()
            .find(|s| s.path == slot_path)
            .expect("r1 sound slot must exist in atlas chunk");
        let expected_ed_bytes = ed_vpk
            .read_entry(&format!("{expected_stock_logical}_c"))
            .unwrap();
        let expected_vanilla_bytes = stock
            .read_entry(&format!("{expected_stock_logical}_c"))
            .unwrap();
        assert_ne!(expected_ed_bytes, expected_vanilla_bytes);

        let actual_r1 = engine
            .bank
            .read_chunk(atlas_chunk_idx, slot.offset, expected_ed_bytes.len());
        assert_eq!(
            actual_r1, expected_ed_bytes,
            "VirtualVpkBank must serve real Ed Edd n Eddy bytes on r1, NOT vanilla!"
        );

        server_handle.abort();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn friendly_mod_names_independent_skin_audio_slots_and_combined_slice_export() {
        use crate::library::{extract_vpk_addon_title, humanize_mod_stem, parse_addons_mods_txt};
        use glamour_vrf::vpk::{VPK_INLINE_ARCHIVE, VpkDirSpec, build_vpk_v2_dir, crc32};

        // 1. Humanized filenames
        assert_eq!(humanize_mod_stem("swedish_calico"), "Swedish Calico");
        assert_eq!(humanize_mod_stem("ed_edd_n_eddy_sfx"), "Ed Edd n Eddy SFX");
        assert_eq!(humanize_mod_stem("cyber-mcginnis_vo"), "Cyber Mcginnis VO");

        // 2. CompLock / mod manager addons/mods.txt parsing
        let base = std::env::temp_dir().join(format!("glamour_names_slots_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let mods_txt = base.join("mods.txt");
        std::fs::write(
            &mods_txt,
            "CompLock pack\npak01_dir.vpk  HUD++  (hud.vpk)\npak07_dir.vpk  No Cloth  (nocloth_dir.vpk)\n",
        )
        .unwrap();
        let parsed = parse_addons_mods_txt(&mods_txt);
        assert_eq!(parsed.get("pak01_dir.vpk").map(String::as_str), Some("HUD++"));
        assert_eq!(parsed.get("pak07_dir.vpk").map(String::as_str), Some("No Cloth"));

        // 3. Embedded addoninfo.txt parsing
        let addon_txt = b"\"AddonInfo\"\n{\n    \"addonTitle\" \"Street Brawl Companion\"\n}\n";
        let vpk_bytes = build_vpk_v2_dir(
            &[VpkDirSpec {
                path: "addoninfo.txt".into(),
                crc32: crc32(addon_txt),
                archive_index: VPK_INLINE_ARCHIVE,
                entry_offset: 0,
                entry_length: addon_txt.len() as u32,
            }],
            addon_txt,
        )
        .unwrap();
        let info_vpk_path = base.join("pak99_dir.vpk");
        std::fs::write(&info_vpk_path, &vpk_bytes).unwrap();
        let opened = VpkArchive::open(&info_vpk_path).unwrap();
        assert_eq!(
            extract_vpk_addon_title(&opened).as_deref(),
            Some("Street Brawl Companion")
        );

        // 4. Independent Skin + Audio slots on the same hero (`nano` with Swedish Calico + synthetic Calico SFX)
        if let (Some(stock_path), Some(calico_path), Some(ed_path)) = (
            discover_stock_vpk_path(),
            env_test_vpk_path("GLAMOUR_TEST_SKIN_VPK"),
            env_test_vpk_path("GLAMOUR_TEST_SFX_VPK"),
        ) {
            let stock = Arc::new(VpkArchive::open(stock_path).unwrap());
            let ed_vpk = VpkArchive::open(ed_path).unwrap();
            let addons_dir = base.join("addons");
            let library_dir = base.join("library");
            std::fs::create_dir_all(&addons_dir).unwrap();
            std::fs::create_dir_all(&library_dir).unwrap();

            // Put Swedish Calico into addons/ with a mods.txt friendly name!
            std::fs::write(
                addons_dir.join("mods.txt"),
                "pak01_dir.vpk  Swedish Calico Pack  (swedish_calico.vpk)\n",
            )
            .unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(&calico_path, addons_dir.join("pak01_dir.vpk")).unwrap();
            #[cfg(not(unix))]
            std::fs::copy(&calico_path, addons_dir.join("pak01_dir.vpk")).unwrap();

            // Build a small valid Calico SFX VPK in library/ using a real stock Calico sound path + real Ed Edd n Eddy vsnd_c payload!
            let calico_sound_path = stock
                .entries
                .keys()
                .find(|k| k.starts_with("sounds/abilities/nano/") && k.ends_with(".vsnd_c"))
                .expect("expected stock Calico ability sound")
                .clone();
            let ed_sound_path = ed_vpk
                .entries
                .keys()
                .find(|k| k.ends_with(".vsnd_c"))
                .expect("expected vsnd_c in ed_edd_n_eddy_sfx")
                .clone();
            let ed_sound_bytes = ed_vpk.read_entry(&ed_sound_path).unwrap();
            let calico_sfx_vpk = build_vpk_v2_dir(
                &[VpkDirSpec {
                    path: calico_sound_path.clone(),
                    crc32: crc32(&ed_sound_bytes),
                    archive_index: VPK_INLINE_ARCHIVE,
                    entry_offset: 0,
                    entry_length: ed_sound_bytes.len() as u32,
                }],
                &ed_sound_bytes,
            )
            .unwrap();
            std::fs::write(library_dir.join("calico_cartoon_sfx.vpk"), &calico_sfx_vpk).unwrap();

            let engine = GlamourEngine::initialize(
                DeviceIdentity::generate(),
                Arc::clone(&stock),
                &addons_dir,
                &library_dir,
                base.join("settings.json"),
                base.join("cache"),
                BTreeMap::new(),
                false,
            )
            .unwrap();

            let snap = engine.snapshot();
            let nano = snap.local_heroes.iter().find(|h| h.slug == "nano").unwrap();
            let skin_mod = nano
                .installed_mods
                .iter()
                .find(|m| m.name == "Swedish Calico Pack")
                .expect("mods.txt friendly title must be used for pak01_dir.vpk");
            let sfx_mod = nano
                .installed_mods
                .iter()
                .find(|m| m.name == "Calico Cartoon SFX")
                .expect("library stem must be humanized");

            // Both Skin AND SFX auto-select independently on Calico!
            assert_eq!(nano.active_skin_mod_id.as_deref(), Some(skin_mod.id.as_str()));
            assert_eq!(nano.active_audio_mod_id.as_deref(), Some(sfx_mod.id.as_str()));

            // Combined slice export merges BOTH Swedish Calico visuals + Calico Cartoon SFX into one VPK!
            let lib = engine.local_library_snapshot();
            let loadouts = engine.active_shareable_loadouts();
            let nano_loadout = loadouts.get("nano").unwrap();
            let (combined_bytes, _sha) = lib
                .export_combined_hero_slice_vpk(
                    nano_loadout.skin.as_ref(),
                    nano_loadout.audio.as_ref(),
                )
                .unwrap();
            let combined_path = base.join("combined_nano.vpk");
            std::fs::write(&combined_path, &combined_bytes).unwrap();
            let combined_vpk = VpkArchive::open(&combined_path).unwrap();
            assert!(combined_vpk.contains(&calico_sound_path));
            assert!(
                combined_vpk
                    .entries
                    .keys()
                    .any(|k| k.ends_with(".vmdl_c") || k.ends_with(".vtex_c"))
            );

            // Turning Skin to Vanilla leaves Audio active!
            let sound_gen_before = engine.snapshot().sound_gen;
            engine
                .select_local_mod_slot("nano", None, Some("skin"))
                .unwrap();
            let snap_skin_off = engine.snapshot();
            assert_eq!(
                snap_skin_off.sound_gen, sound_gen_before,
                "changing skin slot must not unnecessarily rotate sound_gen"
            );
            let nano_skin_off = snap_skin_off
                .local_heroes
                .iter()
                .find(|h| h.slug == "nano")
                .unwrap();
            assert_eq!(nano_skin_off.active_skin_mod_id, None);
            assert_eq!(
                nano_skin_off.active_audio_mod_id.as_deref(),
                Some(sfx_mod.id.as_str())
            );

            // Re-enabling Skin and turning Audio to Vanilla leaves Skin active!
            engine
                .select_local_mod_slot("nano", Some(skin_mod.id.clone()), Some("skin"))
                .unwrap();
            engine
                .select_local_mod_slot("nano", None, Some("audio"))
                .unwrap();
            let snap_audio_off = engine.snapshot();
            assert_ne!(snap_audio_off.sound_gen, sound_gen_before);
            let nano_audio_off = snap_audio_off
                .local_heroes
                .iter()
                .find(|h| h.slug == "nano")
                .unwrap();
            assert_eq!(
                nano_audio_off.active_skin_mod_id.as_deref(),
                Some(skin_mod.id.as_str())
            );
            assert_eq!(nano_audio_off.active_audio_mod_id, None);
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn live_rescan_discovers_dropped_vpk_and_roster_preserves_peer_downloads() {
        use crate::config::RosterPlayerReport;
        use crate::engine::UiCommandEffect;

        let (Some(stock_path), Some(calico_path)) = (
            discover_stock_vpk_path(),
            env_test_vpk_path("GLAMOUR_TEST_SKIN_VPK"),
        ) else {
            return;
        };

        let base = std::env::temp_dir().join(format!("glamour_rescan_filter_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let addons_dir = base.join("addons");
        let library_dir = base.join("library");
        std::fs::create_dir_all(&addons_dir).unwrap();
        std::fs::create_dir_all(&library_dir).unwrap();

        let stock = Arc::new(VpkArchive::open(stock_path).unwrap());
        let engine = GlamourEngine::initialize(
            DeviceIdentity::generate(),
            Arc::clone(&stock),
            &addons_dir,
            &library_dir,
            base.join("settings.json"),
            base.join("cache"),
            BTreeMap::new(),
            false,
        )
        .unwrap();

        // 1. Initially empty library -> Calico (`nano`) has zero installed mods.
        let nano_before = engine
            .snapshot()
            .local_heroes
            .into_iter()
            .find(|h| h.slug == "nano")
            .unwrap();
        assert!(nano_before.installed_mods.is_empty());

        // Drop a brand-new .vpk into library/ AFTER startup without restarting GlamourEngine!
        #[cfg(unix)]
        std::os::unix::fs::symlink(&calico_path, library_dir.join("swedish_calico.vpk")).unwrap();
        #[cfg(not(unix))]
        std::fs::copy(&calico_path, library_dir.join("swedish_calico.vpk")).unwrap();

        let rescan_effect = engine.handle_ui_command(UiCommand::RescanLibrary).unwrap();
        assert!(
            matches!(rescan_effect, UiCommandEffect::SyncAllLocalLoadouts),
            "RescanLibrary must request background sync of all local loadouts"
        );

        let nano_after = engine
            .snapshot()
            .local_heroes
            .into_iter()
            .find(|h| h.slug == "nano")
            .unwrap();
        assert_eq!(nano_after.installed_mods.len(), 1);
        assert_eq!(nano_after.installed_mods[0].name, "Swedish Calico");
        assert!(nano_after.installed_mods[0].safety_ok);
        assert_eq!(
            nano_after.active_skin_mod_id.as_deref(),
            Some(nano_after.installed_mods[0].id.as_str())
        );

        // 2. Switching a local mod returns SyncHeroLoadout so bridge_http triggers live background upload.
        let select_effect = engine
            .handle_ui_command(UiCommand::SelectLocalMod {
                hero_slug: "nano".into(),
                mod_id: Some(nano_after.installed_mods[0].id.clone()),
                slot: Some("skin".into()),
            })
            .unwrap();
        assert!(
            matches!(select_effect, UiCommandEffect::SyncHeroLoadout(ref slug) if slug == "nano"),
            "SelectLocalMod must emit SyncHeroLoadout for live background re-upload"
        );

        // 3. Verify hero_confirmed broadcast on local hero change + room-wide mod selection.
        let mut confirmed_rx = engine.subscribe_hero_confirmed();
        let _wait = engine.on_match_found("424242".into());
        assert_eq!(engine.local_hero_slug(), None);

        engine
            .handle_ui_command(UiCommand::ReportRoster {
                local_hero_slug: Some("atlas".into()),
                players: vec![
                    RosterPlayerReport {
                        hero_slug: "atlas".into(),
                        player_name: "LocalAbrams".into(),
                        is_local: true,
                        team: "ally".into(),
                    },
                    RosterPlayerReport {
                        hero_slug: "nano".into(),
                        player_name: "EnemyCalico".into(),
                        is_local: false,
                        team: "enemy".into(),
                    },
                ],
            })
            .unwrap();
        assert_eq!(engine.local_hero_slug().as_deref(), Some("atlas"));
        assert_eq!(confirmed_rx.try_recv().ok().as_deref(), Some("atlas"));

        // Re-reporting the exact same local hero must NOT emit duplicate hero_confirmed broadcasts.
        engine
            .handle_ui_command(UiCommand::ReportRoster {
                local_hero_slug: Some("atlas".into()),
                players: vec![],
            })
            .unwrap();
        assert!(confirmed_rx.try_recv().is_err());

        let mk_desc = |slug: &str, ch: char| HeroModDescriptor {
            hero_slug: slug.into(),
            slice_sha256: ch.to_string().repeat(64),
            source: "gamebanana".into(),
            gb_mod_id: Some(100),
            gb_file_id: Some(1),
            download_url: Some("https://files.gamebanana.com/mods/test.vpk".into()),
            display_name: format!("{slug} Skin"),
            byte_size: 1024,
            has_visuals: true,
            has_audio: false,
            nsfw: false,
            verified_sfw: true,
            audio_layer: None,
            report_count: None,
        };
        let mut peer_mods = BTreeMap::new();
        peer_mods.insert("nano".into(), mk_desc("nano", '1'));
        peer_mods.insert("chrono".into(), mk_desc("chrono", '2'));
        peer_mods.insert("inferno".into(), mk_desc("inferno", '3'));

        // Roster heroes are queued first, followed by the remaining heroes.
        let needed_roster = engine.process_room_state(
            &[PeerStateWire {
                device_id: "peer_multi".into(),
                roster_heroes: vec!["nano".into(), "chrono".into(), "inferno".into()],
                confirmed_hero: None,
                mods: peer_mods.clone(),
            }],
            Instant::now() + Duration::from_secs(3),
        );
        let fetched_roster_slugs: Vec<String> = needed_roster.iter().map(|(s, _, _)| s.clone()).collect();
        assert_eq!(
            fetched_roster_slugs,
            vec!["nano", "chrono", "inferno"]
        );

        // Confirmation keeps existing downloads in flight.
        let needed_confirmed = engine.process_room_state(
            &[PeerStateWire {
                device_id: "peer_multi".into(),
                roster_heroes: vec!["nano".into(), "chrono".into(), "inferno".into()],
                confirmed_hero: Some("chrono".into()),
                mods: peer_mods.clone(),
            }],
            Instant::now() + Duration::from_secs(3),
        );
        assert!(needed_confirmed.is_empty());
        assert_eq!(engine.peer_confirmed_hero("peer_multi").as_deref(), Some("chrono"));
        let mut active_peer_slugs: Vec<String> = engine
            .snapshot()
            .match_state
            .peers
            .iter()
            .map(|p| p.hero_slug.clone())
            .collect();
        active_peer_slugs.sort();
        assert_eq!(active_peer_slugs, vec!["chrono", "inferno", "nano"]);

        // Pre-roster lobby (before Panorama reports any roster) falls back to all peer.mods.keys().
        let _wait2 = engine.on_match_found("424243".into());
        let needed_pre_roster = engine.process_room_state(
            &[PeerStateWire {
                device_id: "peer_multi".into(),
                roster_heroes: vec!["nano".into(), "chrono".into(), "inferno".into()],
                confirmed_hero: None,
                mods: peer_mods,
            }],
            Instant::now() + Duration::from_secs(3),
        );
        assert_eq!(
            needed_pre_roster.len(),
            3,
            "pre-roster lobby must preserve fallback to all peer.mods.keys()"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn global_pack_one_click_toggle_preserves_other_hero_mods_and_bumps_sound_gen_once() {
        let (Some(stock_path), Some(calico_vpk), Some(ed_vpk)) = (
            discover_stock_vpk_path(),
            env_test_vpk_path("GLAMOUR_TEST_SKIN_VPK"),
            env_test_vpk_path("GLAMOUR_TEST_SFX_VPK"),
        ) else {
            return;
        };

        let base = std::env::temp_dir().join(format!("glamour_global_pack_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let addons = base.join("addons");
        let library = base.join("library");
        let cache = base.join("cache");
        std::fs::create_dir_all(&addons).unwrap();
        std::fs::create_dir_all(&library).unwrap();
        std::fs::create_dir_all(&cache).unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&calico_vpk, library.join("swedish_calico.vpk")).unwrap();
            std::os::unix::fs::symlink(&ed_vpk, library.join("ed_edd_n_eddy_sfx.vpk")).unwrap();
        }
        #[cfg(not(unix))]
        {
            std::fs::copy(&calico_vpk, library.join("swedish_calico.vpk")).unwrap();
            std::fs::copy(&ed_vpk, library.join("ed_edd_n_eddy_sfx.vpk")).unwrap();
        }

        let stock = Arc::new(VpkArchive::open(&stock_path).unwrap());
        let id = DeviceIdentity::load_or_create(&base.join("device.key")).unwrap();
        let engine = GlamourEngine::initialize(
            id,
            stock,
            &addons,
            &library,
            base.join("settings.json"),
            cache,
            BTreeMap::new(),
            false,
        )
        .unwrap();

        let snap0 = engine.snapshot();
        assert_eq!(
            snap0.global_packs.len(),
            1,
            "only multi-hero Ed Edd n Eddy should appear as a global pack (not single-hero Calico)"
        );
        let ed_pack = &snap0.global_packs[0];
        assert!(ed_pack.hero_count >= 40);
        assert_eq!(ed_pack.active_hero_count, ed_pack.hero_count);
        assert!(ed_pack.has_audio && !ed_pack.has_visuals);
        let pack_id = ed_pack.pack_id.clone();
        let total_heroes = ed_pack.hero_count;

        // Verify Swedish Calico is active on Calico (nano) and has pack_hero_count == 1.
        let nano0 = snap0.local_heroes.iter().find(|h| h.slug == "nano").unwrap();
        let calico_skin_id = nano0.active_skin_mod_id.clone().expect("Calico skin active");
        let calico_mod = nano0.installed_mods.iter().find(|m| m.id == calico_skin_id).unwrap();
        assert_eq!(calico_mod.pack_hero_count, 1);

        // 1-click Disable All on Ed Edd n Eddy -> turns off all 44 heroes, advances sound_gen ONCE,
        // and leaves Swedish Calico skin intact!
        let gen_before = snap0.sound_gen;
        engine
            .handle_ui_command(UiCommand::SelectGlobalPack {
                pack_id: pack_id.clone(),
                enabled: false,
                slot: None,
                override_custom: false,
            })
            .unwrap();
        let snap1 = engine.snapshot();
        assert_eq!(snap1.sound_gen, (gen_before + 1) % 4, "sound_gen must bump exactly once");
        assert_eq!(snap1.global_packs[0].active_hero_count, 0);
        let nano1 = snap1.local_heroes.iter().find(|h| h.slug == "nano").unwrap();
        assert_eq!(nano1.active_audio_mod_id, None);
        assert_eq!(
            nano1.active_skin_mod_id.as_deref(),
            Some(calico_skin_id.as_str()),
            "disabling global audio pack must not disturb independent hero skin"
        );

        // 1-click Enable All -> turns on all 44 heroes again, advancing sound_gen ONCE.
        engine
            .handle_ui_command(UiCommand::SelectGlobalPack {
                pack_id: pack_id.clone(),
                enabled: true,
                slot: None,
                override_custom: false,
            })
            .unwrap();
        let snap2 = engine.snapshot();
        assert_eq!(snap2.sound_gen, (gen_before + 2) % 4);
        assert_eq!(snap2.global_packs[0].active_hero_count, total_heroes);

        // Override just Calico's audio off -> global pack reports partial count (total - 1)
        // and audio-only change does NOT trigger pending_skin_reload.
        engine.on_local_server_spawned("dl_hideout");
        engine.on_server_connected(true);
        assert!(engine.snapshot().match_state.can_quick_reload_skin);
        assert!(!engine.snapshot().match_state.pending_skin_reload);

        engine
            .handle_ui_command(UiCommand::SelectLocalMod {
                hero_slug: "nano".into(),
                mod_id: None,
                slot: Some("audio".into()),
            })
            .unwrap();
        let snap3 = engine.snapshot();
        assert_eq!(snap3.global_packs[0].active_hero_count, total_heroes - 1);
        assert!(
            !snap3.match_state.pending_skin_reload,
            "audio-only switch must not request a map reload"
        );

        // Switching Calico's 3D skin sets pending_skin_reload = true, cleared on map reload.
        engine
            .handle_ui_command(UiCommand::SelectLocalMod {
                hero_slug: "nano".into(),
                mod_id: None,
                slot: Some("skin".into()),
            })
            .unwrap();
        let snap4 = engine.snapshot();
        assert!(snap4.match_state.can_quick_reload_skin);
        assert!(snap4.match_state.pending_skin_reload);

        engine.on_map_loading("dl_hideout");
        assert!(!engine.snapshot().match_state.pending_skin_reload);

        // Connecting to a remote party/match server immediately hides quick-reload safety gate.
        engine.on_server_connected(false);
        assert!(!engine.snapshot().match_state.can_quick_reload_skin);
        engine.on_local_server_spawned("new_player_basics");
        assert!(engine.snapshot().match_state.can_quick_reload_skin);
        let _ = engine.on_match_found("151038107".into());
        assert!(!engine.snapshot().match_state.can_quick_reload_skin);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn real_addons_low_detail_map_engineer_skin_and_vo_classify_and_validate_cleanly() {
        use glamour_safety::classifier::classify_vpk;
        use glamour_safety::validator::SafetyPolicy;
        use glamour_vrf::hero_catalog::HeroCatalog;
        use glamour_vrf::remap::{HeroRootPaths, remap_hero_mod};
        use glamour_vrf::sound_switch::HeroSoundSlotPlan;

        let Some(stock_path) = discover_stock_vpk_path() else {
            return;
        };
        let addons_dir = stock_path.parent().unwrap().join("addons");

        let stock = Arc::new(VpkArchive::open(&stock_path).unwrap());
        let catalog = HeroCatalog::from_stock_vpk(&stock).unwrap();
        let policy = SafetyPolicy::default();

        // 1. pak16_dir.vpk (execs Low detail map) must NEVER leak into any hero slice.
        let pak16 = addons_dir.join("pak16_dir.vpk");
        let vpk16 = pak16.exists().then(|| VpkArchive::open(&pak16).unwrap())
            .filter(|vpk| vpk.entries.keys().any(|p| p.starts_with("maps/")));
        if let Some(vpk16) = vpk16 {
            let cls16 = classify_vpk(&catalog, &vpk16).unwrap();
            assert!(
                cls16.heroes.is_empty(),
                "low detail map mod pak16 must classify 0 heroes, got: {:?}",
                cls16.heroes.keys().collect::<Vec<_>>()
            );
        }

        // Build sound plans as engine does.
        let mut sound_plans = BTreeMap::new();
        for (slug, hero) in &catalog.heroes {
            if let Some(se_path) = &hero.roots.hero_soundevents_c
                && let Ok(plan) = HeroSoundSlotPlan::build_lazy(
                    &stock,
                    slug,
                    se_path,
                    crate::engine::NUM_ROTATING_GENS,
                )
            {
                sound_plans.insert(slug.clone(), plan);
            }
        }

        let forge_info = catalog.get("forge").expect("McGinnis (`forge`) in catalog");

        // 2. pak03_dir.vpk (Engineer as McGinnis) must pass skin & loop audio safety and never use stale mods.txt title.
        let pak03 = addons_dir.join("pak03_dir.vpk");
        let has_forge_skin = pak03.exists()
            && classify_vpk(&catalog, &VpkArchive::open(&pak03).unwrap()).unwrap()
                .heroes.get("forge").is_some_and(|h| !h.model_files.is_empty());
        if has_forge_skin {
            let vpk03 = VpkArchive::open(&pak03).unwrap();
            let visual_roots = HeroRootPaths {
                slug: forge_info.roots.slug.clone(),
                model_vmdl_c: forge_info.roots.model_vmdl_c.clone(),
                hero_soundevents_c: None,
                vo_soundevents_c: None,
            };
            let remapped = remap_hero_mod(&stock, &vpk03, &visual_roots, 0)
                .expect("pak03 visual remap must succeed");
            assert!(remapped.files.contains_key(forge_info.roots.model_vmdl_c.as_deref().unwrap()));

            if let Some(plan) = sound_plans.get("forge") {
                let (sfx_files, _) = plan
                    .materialize_mod_overrides(0, &vpk03)
                    .expect("pak03 ability SFX materialization must succeed");
                assert!(!sfx_files.is_empty());
            }
        }

        // 3. pak04_dir.vpk (Engineer VOICELINES, 524 clips) must remap cleanly into vo_sm_ slots.
        let pak04 = addons_dir.join("pak04_dir.vpk");
        let has_forge_vo = pak04.exists()
            && classify_vpk(&catalog, &VpkArchive::open(&pak04).unwrap()).unwrap()
                .heroes.get("forge").is_some_and(|h| h.sound_files.iter().any(|p| p.starts_with("sounds/vo/")));
        if has_forge_vo && forge_info.roots.vo_soundevents_c.is_some() {
            let vpk04 = VpkArchive::open(&pak04).unwrap();
            let vo_roots = HeroRootPaths {
                slug: forge_info.roots.slug.clone(),
                model_vmdl_c: None,
                hero_soundevents_c: None,
                vo_soundevents_c: forge_info.roots.vo_soundevents_c.clone(),
            };
            let vo_bundle = remap_hero_mod(&stock, &vpk04, &vo_roots, 0)
                .expect("pak04 524-clip VO remap must succeed");
            assert!(
                vo_bundle
                    .files
                    .keys()
                    .any(|k| k.contains("/vo_sm_")),
                "pak04 must populate vo_sm_ slots"
            );
        }

        // 4. Full LocalModLibrary::scan on addons_dir verifies pak03/pak04 naming and safety split.
        if has_forge_skin && has_forge_vo {
            let empty_lib = std::env::temp_dir().join(format!("glamour_scan_empty_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&empty_lib);
            std::fs::create_dir_all(&empty_lib).unwrap();
            let lib = crate::library::LocalModLibrary::scan(
                &stock,
                &catalog,
                &sound_plans,
                &addons_dir,
                &empty_lib,
                &policy,
            )
            .unwrap();
            let _ = std::fs::remove_dir_all(&empty_lib);

            let forge_mods = lib.by_hero.get("forge").expect("forge mods discovered");
            if let Some(m3) = forge_mods.iter().find(|m| m.source_vpk_path.ends_with("pak03_dir.vpk")) {
                assert_ne!(m3.display_name, "Sound stack update cap");
                assert!(!m3.corrupt, "pak03 must not be corrupt: {:?}", m3.safety_notes);
                assert!(m3.skin_safety_ok, "pak03 skin must pass safety: {:?}", m3.safety_notes);
                assert!(m3.audio_safety_ok, "pak03 loop audio must pass 30s safety: {:?}", m3.safety_notes);
            }
            if let Some(m4) = forge_mods.iter().find(|m| m.source_vpk_path.ends_with("pak04_dir.vpk")) {
                assert_ne!(m4.display_name, "Brighter lighting");
                assert!(!m4.corrupt, "pak04 must not be corrupt: {:?}", m4.safety_notes);
                assert!(m4.audio_safety_ok, "pak04 VO must pass safety: {:?}", m4.safety_notes);
            }
        }
    }

    #[test]
    fn stale_mods_txt_split_export_and_oversized_sync_exclusion() {
        use crate::library::LocalModLibrary;
        use glamour_safety::validator::SafetyPolicy;
        use glamour_vrf::hero_catalog::HeroCatalog;
        use glamour_vrf::sound_switch::HeroSoundSlotPlan;
        use glamour_vrf::vpk::{VPK_INLINE_ARCHIVE, VpkDirSpec, build_vpk_v2_dir, crc32};

        let Some(stock_path) = discover_stock_vpk_path() else {
            return;
        };

        let base = std::env::temp_dir().join(format!("glamour_stale_split_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let addons = base.join("addons");
        let library = base.join("library");
        let cache = base.join("cache");
        std::fs::create_dir_all(&addons).unwrap();
        std::fs::create_dir_all(&library).unwrap();
        std::fs::create_dir_all(&cache).unwrap();

        let stock = Arc::new(VpkArchive::open(stock_path).unwrap());
        let catalog = HeroCatalog::from_stock_vpk(&stock).unwrap();
        let nano = catalog.get("nano").unwrap();
        let nano_model_path = nano.roots.model_vmdl_c.as_deref().unwrap();
        let nano_model_bytes = stock.read_entry(nano_model_path).unwrap();
        let nano_se_path = nano.roots.hero_soundevents_c.as_deref().unwrap();
        let plan = HeroSoundSlotPlan::build_lazy(&stock, "nano", nano_se_path, 4).unwrap();
        let (first_sound_logical, _) = plan.stock_to_slot_stem.iter().next().unwrap();
        let first_sound_c = format!("{first_sound_logical}_c");
        // Use a known-valid cue independent of stock codec and loop metadata.
        use glamour_vrf::kv3_ast::{Kv3Document, Kv3Node, Kv3Value};
        use glamour_vrf::vrf::{RESOURCE_HEADER_VERSION, VrfBlock, VrfResource};
        let uint = |value| Kv3Node { flag: 0, value: Kv3Value::UInt32(value) };
        let ctrl = Kv3Document {
            format_guid: [0; 16],
            comp_method: 0,
            root: Kv3Node::object(vec![
                ("_class".into(), Kv3Node::string("CVoiceContainerDefault")),
                ("m_vSound".into(), Kv3Node::object(vec![
                    ("m_nFormat".into(), Kv3Node::string("PCM16")),
                    ("m_nBits".into(), uint(16)),
                    ("m_nRate".into(), uint(22050)),
                    ("m_nChannels".into(), uint(1)),
                    ("m_nLoopStart".into(), Kv3Node { flag: 0, value: Kv3Value::Int32(-1) }),
                    ("m_flDuration".into(), Kv3Node::double(0.1)),
                    ("m_nSampleCount".into(), uint(2205)),
                    ("m_nStreamingSize".into(), uint(4410)),
                ])),
            ]),
        }.serialize(false).unwrap();
        let sound_bytes = VrfResource {
            header_version: RESOURCE_HEADER_VERSION,
            resource_version: 1,
            blocks: vec![VrfBlock { tag: *b"CTRL", data: ctrl }],
            trailing_data: vec![0; 4410],
        }.serialize().unwrap();

        // pak01_dir.vpk: embedded addoninfo.txt = "Real Mod Name" + both skin AND audio for Calico (`nano`).
        let addoninfo = b"\"AddonInfo\"\n{\n    addontitle \"Real Mod Name\"\n}\n".to_vec();
        let pak01_bytes = build_vpk_v2_dir(
            &[
                VpkDirSpec {
                    path: "addoninfo.txt".into(),
                    crc32: crc32(&addoninfo),
                    archive_index: VPK_INLINE_ARCHIVE,
                    entry_offset: 0,
                    entry_length: addoninfo.len() as u32,
                },
                VpkDirSpec {
                    path: nano_model_path.into(),
                    crc32: crc32(&nano_model_bytes),
                    archive_index: VPK_INLINE_ARCHIVE,
                    entry_offset: addoninfo.len() as u32,
                    entry_length: nano_model_bytes.len() as u32,
                },
                VpkDirSpec {
                    path: first_sound_c.clone(),
                    crc32: crc32(&sound_bytes),
                    archive_index: VPK_INLINE_ARCHIVE,
                    entry_offset: (addoninfo.len() + nano_model_bytes.len()) as u32,
                    entry_length: sound_bytes.len() as u32,
                },
            ],
            &[addoninfo.as_slice(), nano_model_bytes.as_slice(), sound_bytes.as_slice()].concat(),
        )
        .unwrap();
        std::fs::write(addons.join("pak01_dir.vpk"), &pak01_bytes).unwrap();

        // pak02_dir.vpk: no embedded title, audio-only mod for Calico (`nano`).
        let pak02_bytes = build_vpk_v2_dir(
            &[VpkDirSpec {
                path: first_sound_c.clone(),
                crc32: crc32(&sound_bytes),
                archive_index: VPK_INLINE_ARCHIVE,
                entry_offset: 0,
                entry_length: sound_bytes.len() as u32,
            }],
            &sound_bytes,
        )
        .unwrap();
        std::fs::write(addons.join("pak02_dir.vpk"), &pak02_bytes).unwrap();

        // Stale mods.txt conflicting with pak01's embedded title AND giving pak02 a bogus title.
        std::fs::write(
            addons.join("mods.txt"),
            "pak01_dir.vpk    Wrong Title\npak02_dir.vpk    Another Wrong Title\n",
        )
        .unwrap();

        let mut sound_plans = BTreeMap::new();
        sound_plans.insert("nano".into(), plan);
        let lib = LocalModLibrary::scan(
            &stock,
            &catalog,
            &sound_plans,
            &addons,
            &library,
            &SafetyPolicy::default(),
        )
        .unwrap();

        let nano_mods = lib.by_hero.get("nano").unwrap();
        let m1 = nano_mods
            .iter()
            .find(|m| m.source_vpk_path.ends_with("pak01_dir.vpk"))
            .unwrap();
        let m2 = nano_mods
            .iter()
            .find(|m| m.source_vpk_path.ends_with("pak02_dir.vpk"))
            .unwrap();
        assert_eq!(m1.display_name, "Real Mod Name");
        assert_ne!(
            m2.display_name, "Another Wrong Title",
            "stale mods.txt must not poison pak02"
        );
        assert!(
            m2.display_name.contains("Calico") && m2.display_name.contains("pak02"),
            "expected smart fallback for pak02, got: {}",
            m2.display_name
        );

        // Verify split-slot export strips audio when only Skin is selected, and strips visuals when only Audio is selected.
        let (skin_only_bytes, _) = lib.export_combined_hero_slice_vpk(Some(m1), None).unwrap();
        let skin_only_path = base.join("skin_only.vpk");
        std::fs::write(&skin_only_path, &skin_only_bytes).unwrap();
        let skin_only_vpk = VpkArchive::open(&skin_only_path).unwrap();
        assert!(skin_only_vpk.contains(nano_model_path));
        assert!(
            !skin_only_vpk.entries.keys().any(|k| k.ends_with(".vsnd_c")),
            "skin-only export of dual mod must exclude audio"
        );

        let (audio_only_bytes, _) = lib.export_combined_hero_slice_vpk(None, Some(m1)).unwrap();
        let audio_only_path = base.join("audio_only.vpk");
        std::fs::write(&audio_only_path, &audio_only_bytes).unwrap();
        let audio_only_vpk = VpkArchive::open(&audio_only_path).unwrap();
        assert!(audio_only_vpk.contains(&first_sound_c));
        assert!(
            !audio_only_vpk
                .entries
                .keys()
                .any(|k| k.ends_with(".vmdl_c") || k.ends_with(".vmat_c") || k.ends_with(".vtex_c")),
            "audio-only export of dual mod must exclude visuals"
        );

        // The two slots of one mod have independent transfer limits.
        assert!(skin_only_bytes.len() > audio_only_bytes.len());
        let capped = LocalModLibrary::scan(
            &stock, &catalog, &sound_plans, &addons, &library,
            &SafetyPolicy { max_bundle_bytes: audio_only_bytes.len(), ..Default::default() },
        ).unwrap();
        let dual = capped.by_hero["nano"].iter().find(|m| m.id == m1.id).unwrap();
        assert!(!dual.skin_safety_ok && dual.audio_safety_ok, "{:?}", dual.safety_notes);
        assert!(dual.safety_notes.iter().any(|note| note.contains("OversizedBundle: Skin")));

        // Verify >MAX_UNTRUSTED_VPK_BYTES (160 MiB) slice is local-only: selectable locally (`!corrupt`),
        // excluded from online shareables.
        let pad_path = format!(
            "{}__pad_dummy.vtex_c",
            nano.dir_prefixes
                .first()
                .unwrap_or(&"models/heroes_staging/nano/".to_string())
        );
        let pad_bytes = vec![b'A'; glamour_vrf::vpk::MAX_UNTRUSTED_VPK_BYTES + 1024 * 1024];
        let oversized_bytes = build_vpk_v2_dir(
            &[
                VpkDirSpec {
                    path: nano_model_path.into(),
                    crc32: crc32(&nano_model_bytes),
                    archive_index: VPK_INLINE_ARCHIVE,
                    entry_offset: 0,
                    entry_length: nano_model_bytes.len() as u32,
                },
                VpkDirSpec {
                    path: pad_path,
                    crc32: crc32(&pad_bytes),
                    archive_index: VPK_INLINE_ARCHIVE,
                    entry_offset: nano_model_bytes.len() as u32,
                    entry_length: pad_bytes.len() as u32,
                },
            ],
            &[nano_model_bytes.as_slice(), pad_bytes.as_slice()].concat(),
        )
        .unwrap();
        let _ = std::fs::remove_file(addons.join("pak01_dir.vpk"));
        let _ = std::fs::remove_file(addons.join("pak02_dir.vpk"));
        std::fs::write(library.join("oversized_calico.vpk"), &oversized_bytes).unwrap();

        let engine = GlamourEngine::initialize(
            DeviceIdentity::generate(),
            stock,
            &addons,
            &library,
            base.join("settings.json"),
            cache,
            BTreeMap::new(),
            false,
        )
        .unwrap();
        let snap = engine.snapshot();
        let nano_entry = snap.local_heroes.iter().find(|h| h.slug == "nano").unwrap();
        assert_eq!(nano_entry.installed_mods.len(), 1);
        let big_mod = &nano_entry.installed_mods[0];
        assert!(big_mod.local_only);
        assert!(!big_mod.corrupt);
        assert_eq!(nano_entry.active_skin_mod_id.as_deref(), Some(big_mod.id.as_str()));

        let (roster, descs) = engine.shareable_local_mods();
        assert!(
            !roster.contains(&"nano".to_string()) && !descs.contains_key("nano"),
            ">MAX_UNTRUSTED_VPK_BYTES mod must never be included in online shareable_local_mods"
        );
        assert!(!engine.active_shareable_loadouts().contains_key("nano"));

        // A local-only skin must not suppress a separately equipped, shareable sound.
        std::fs::write(addons.join("pak02_dir.vpk"), &pak02_bytes).unwrap();
        engine.rescan_local_library().unwrap();
        let loadout = engine.active_shareable_loadouts().remove("nano").unwrap();
        assert!(loadout.skin.is_none());
        assert_eq!(loadout.audio.as_ref().unwrap().slice_sha256, m2.slice_sha256);
        assert_eq!(engine.active_shareable_slice_key("nano"), loadout.slice_key());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn bridge_shutdown_endpoint_validates_token_and_signals_notify() {
        use crate::bridge_http::start_bridge_server_with_shutdown;
        use crate::sync_client::SyncClient;
        use tokio::sync::Notify;

        let Some(stock_path) = discover_stock_vpk_path() else {
            return;
        };
        let base = std::env::temp_dir().join(format!("glamour_shutdown_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let addons = base.join("addons");
        let library = base.join("library");
        let cache = base.join("cache");
        std::fs::create_dir_all(&addons).unwrap();
        std::fs::create_dir_all(&library).unwrap();
        std::fs::create_dir_all(&cache).unwrap();

        let stock = Arc::new(VpkArchive::open(stock_path).unwrap());
        let engine = GlamourEngine::initialize(
            DeviceIdentity::generate(),
            stock,
            &addons,
            &library,
            base.join("settings.json"),
            cache,
            BTreeMap::new(),
            false,
        )
        .unwrap();
        let sync_client = SyncClient::new(Arc::clone(&engine));
        let notify = Arc::new(Notify::new());
        let (addr, handle) = start_bridge_server_with_shutdown(
            engine,
            sync_client,
            "secret-tok".into(),
            0,
            Arc::clone(&notify),
        )
        .await
        .unwrap();

        let client = reqwest::Client::new();
        let bad = client
            .post(format!("http://{addr}/api/shutdown?token=wrong"))
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), reqwest::StatusCode::UNAUTHORIZED);

        let notified = notify.notified();
        let ok = client
            .post(format!("http://{addr}/api/shutdown?token=secret-tok"))
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), reqwest::StatusCode::OK);
        tokio::time::timeout(Duration::from_secs(2), notified)
            .await
            .expect("POST /api/shutdown must notify agent shutdown");

        handle.abort();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn match_found_preserves_local_audio_unmodded_peers_stay_visible_and_settings_are_fast() {
        let (Some(stock_path), Some(calico_vpk), Some(ed_vpk)) = (
            discover_stock_vpk_path(),
            env_test_vpk_path("GLAMOUR_TEST_SKIN_VPK"),
            env_test_vpk_path("GLAMOUR_TEST_SFX_VPK"),
        ) else {
            return;
        };

        let base = std::env::temp_dir().join(format!(
            "glamour_regression_fixes_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let addons = base.join("addons");
        let library = base.join("library");
        let cache = base.join("cache");
        std::fs::create_dir_all(&addons).unwrap();
        std::fs::create_dir_all(&library).unwrap();
        std::fs::create_dir_all(&cache).unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&calico_vpk, library.join("swedish_calico.vpk")).unwrap();
            std::os::unix::fs::symlink(&ed_vpk, library.join("ed_edd_n_eddy_sfx.vpk")).unwrap();
        }
        #[cfg(not(unix))]
        {
            std::fs::copy(&calico_vpk, library.join("swedish_calico.vpk")).unwrap();
            std::fs::copy(&ed_vpk, library.join("ed_edd_n_eddy_sfx.vpk")).unwrap();
        }

        let stock = Arc::new(VpkArchive::open(&stock_path).unwrap());
        let engine = GlamourEngine::initialize(
            DeviceIdentity::generate(),
            stock,
            &addons,
            &library,
            base.join("settings.json"),
            cache,
            BTreeMap::new(),
            false,
        )
        .unwrap();

        // 1. Unpublished local mods must NEVER emit fabricated /v1/slices/<digest> descriptors.
        let mut upd_rx = engine.subscribe_loadout_updated();
        let (pub_roster0, pub_mods0) = engine.shareable_local_mods();
        assert!(pub_roster0.is_empty() && pub_mods0.is_empty());

        let nano_loadout = engine
            .active_shareable_loadouts()
            .get("nano")
            .cloned()
            .expect("nano shareable loadout");
        engine.register_published_descriptor(
            nano_loadout.slice_key().unwrap(),
            HeroModDescriptor {
                hero_slug: "nano".into(),
                slice_sha256: "a".repeat(64),
                source: "r2".into(),
                gb_mod_id: None,
                gb_file_id: None,
                download_url: Some(format!("https://glamour.rndaom.com/v1/slices/{}", "a".repeat(64))),
                display_name: "Swedish Calico".into(),
                byte_size: 1024,
                has_visuals: true,
                has_audio: true,
                nsfw: false,
                verified_sfw: false,
                audio_layer: None,
                report_count: None,
            },
        );
        assert!(upd_rx.try_recv().is_ok(), "register_published_descriptor must broadcast loadout update");
        let (_, pub_mods1) = engine.shareable_local_mods();
        assert!(pub_mods1.contains_key("nano"));

        // 2. Non-master settings patch while in Hideout must NOT rotate sound_gen unnecessarily.
        let gen0 = engine.snapshot().sound_gen;
        engine
            .handle_ui_command(UiCommand::UpdateSettings {
                patch: crate::config::SettingsPatch {
                    max_download_wait_ms: Some(4000),
                    allow_stranger_uploads: Some(true),
                    ..Default::default()
                },
            })
            .unwrap();
        assert_eq!(engine.snapshot().sound_gen, gen0);

        // 3. on_match_found rotates sound_gen AND immediately populates local audio into the new gen!
        let _ = engine.on_match_found("900001".into());
        let match_gen = engine.snapshot().sound_gen;
        assert_eq!(match_gen, (gen0 + 1) % 4);
        let (active_gen, active_files) = engine
            .bank
            .active_hero_files("atlas")
            .expect("atlas local audio must remain populated after on_match_found");
        assert_eq!(active_gen, match_gen);
        let expected_prefix = format!("sounds/glamour/atlas/r{match_gen}/sfx_");
        assert!(
            active_files.keys().any(|k| k.starts_with(&expected_prefix)),
            "expected local SFX materialized in r{match_gen}, got {:?}",
            active_files.keys().take(5).collect::<Vec<_>>()
        );

        // 4. Connected peer playing an unmodded hero MUST stay visible in UI,
        //    and departing peers must be pruned cleanly.
        let mk_desc = |slug: &str, ch: char| HeroModDescriptor {
            hero_slug: slug.into(),
            slice_sha256: ch.to_string().repeat(64),
            source: "r2".into(),
            gb_mod_id: None,
            gb_file_id: None,
            download_url: Some(format!("https://glamour.rndaom.com/v1/slices/{}", ch.to_string().repeat(64))),
            display_name: format!("{slug} Mod"),
            byte_size: 2048,
            has_visuals: false,
            has_audio: true,
            nsfw: false,
            verified_sfw: false,
            audio_layer: None,
            report_count: None,
        };
        let mut many_mods = BTreeMap::new();
        for (i, slug) in ["atlas", "bebop", "chrono", "drifter", "forge", "ghost", "haze", "inferno"]
            .iter()
            .enumerate()
        {
            many_mods.insert((*slug).to_string(), mk_desc(slug, char::from(b'1' + (i as u8))));
        }

        // All shared audio packs should be queued before the roster arrives.
        let pre_fetch = engine.process_room_state(
            &[PeerStateWire {
                device_id: "win_friend".into(),
                roster_heroes: many_mods.keys().cloned().collect(),
                confirmed_hero: None,
                mods: many_mods.clone(),
            }],
            Instant::now() + Duration::from_secs(3),
        );
        assert_eq!(pre_fetch.len(), many_mods.len());

        // Confirming an unmodded hero keeps the other audio packs visible.
        let _ = engine.process_room_state(
            &[PeerStateWire {
                device_id: "win_friend".into(),
                roster_heroes: many_mods.keys().cloned().collect(),
                confirmed_hero: Some("warden".into()),
                mods: many_mods,
            }],
            Instant::now() + Duration::from_secs(3),
        );
        let unmodded_peers = engine.snapshot().match_state.peers;
        assert_eq!(unmodded_peers.len(), pre_fetch.len());
        assert!(unmodded_peers.iter().all(|p| p.peer_id == "win_friend" && p.has_audio));

        // Peer disconnects -> pruned from UI completely!
        let _ = engine.process_room_state(&[], Instant::now() + Duration::from_secs(3));
        assert!(engine.snapshot().match_state.peers.is_empty());

        // 5. DirectMaterialized Windows mount keeps sound_gen pinned at 0 on match transitions.
        engine.on_match_ended();
        engine.set_mount_mode("direct");
        let _ = engine.on_match_found("900002".into());
        assert_eq!(engine.snapshot().sound_gen, 0);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn live_settings_sync_preserves_friend_nicknames_server_url_unquarantine_and_roster_names() {
        let Some(stock_path) = discover_stock_vpk_path() else {
            return;
        };
        let base = std::env::temp_dir().join(format!(
            "glamour-settings-sync-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let addons = base.join("addons");
        let library = base.join("library");
        let cache_dir = base.join("cache");
        std::fs::create_dir_all(&addons).unwrap();
        std::fs::create_dir_all(&library).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();

        let settings_path = base.join("settings.json");
        let q1 = "a".repeat(64);
        let q2 = "b".repeat(64);
        let mut init_settings = crate::config::GlamourSettings::default();
        init_settings.quarantined_hashes.insert(q1.clone());
        init_settings.quarantined_hashes.insert(q2.clone());
        init_settings.save(&settings_path).unwrap();

        let stock = Arc::new(VpkArchive::open(&stock_path).unwrap());
        let engine = GlamourEngine::initialize(
            DeviceIdentity::generate(),
            stock,
            &addons,
            &library,
            settings_path.clone(),
            cache_dir,
            BTreeMap::new(),
            false,
        )
        .unwrap();

        // 1. Desktop writes a friend nickname to settings.json then forwards SetPeerOverride
        //    (uppercase peer_id) to live agent: nickname MUST survive and peer_id normalizes!
        let friend_upper = "C".repeat(64);
        let friend_lower = friend_upper.to_ascii_lowercase();
        let mut disk = crate::config::GlamourSettings::load_or_default(&settings_path);
        disk.trusted_peers.insert(friend_lower.clone());
        disk.trusted_peer_names
            .insert(friend_lower.clone(), "BestFriend".into());
        disk.save(&settings_path).unwrap();

        engine
            .handle_ui_command(UiCommand::SetPeerOverride {
                peer_id: friend_upper.clone(),
                hidden: Some(true),
                muted: Some(true),
                trusted: Some(true),
            })
            .unwrap();
        let saved_after_override = crate::config::GlamourSettings::load_or_default(&settings_path);
        assert!(saved_after_override.trusted_peers.contains(&friend_lower));
        assert!(saved_after_override.hidden_peers.contains(&friend_lower));
        assert!(saved_after_override.muted_peers.contains(&friend_lower));
        assert_eq!(
            saved_after_override
                .trusted_peer_names
                .get(&friend_lower)
                .map(String::as_str),
            Some("BestFriend"),
            "live SetPeerOverride must preserve Desktop-written friend nickname"
        );

        // 2. UpdateSettings with server_url persists cleanly without being clobbered.
        engine
            .handle_ui_command(UiCommand::UpdateSettings {
                patch: crate::config::SettingsPatch {
                    server_url: Some("http://127.0.0.1:8787/".into()),
                    ..Default::default()
                },
            })
            .unwrap();
        let saved_after_url = crate::config::GlamourSettings::load_or_default(&settings_path);
        assert_eq!(saved_after_url.server_url, "http://127.0.0.1:8787");
        assert_eq!(engine.effective_server_url(), "http://127.0.0.1:8787");

        // 3. UnquarantineHash removes one hash, then clears all, and persists to disk.
        engine
            .handle_ui_command(UiCommand::UnquarantineHash {
                hash: Some(q1.to_ascii_uppercase()),
            })
            .unwrap();
        let saved_after_unq1 = crate::config::GlamourSettings::load_or_default(&settings_path);
        assert!(!saved_after_unq1.quarantined_hashes.contains(&q1));
        assert!(saved_after_unq1.quarantined_hashes.contains(&q2));

        engine
            .handle_ui_command(UiCommand::UnquarantineHash { hash: None })
            .unwrap();
        let saved_after_unq_all = crate::config::GlamourSettings::load_or_default(&settings_path);
        assert!(saved_after_unq_all.quarantined_hashes.is_empty());

        // 4. Transient empty/Unnamed roster report must preserve a previously known player name.
        let _ = engine.on_match_found("910001".into());
        let peer_desc = HeroModDescriptor {
            hero_slug: "atlas".into(),
            slice_sha256: "d".repeat(64),
            source: "r2".into(),
            gb_mod_id: None,
            gb_file_id: None,
            download_url: Some(format!("/v1/slices/{}", "d".repeat(64))),
            display_name: "Abrams Mod".into(),
            byte_size: 2048,
            has_visuals: true,
            has_audio: false,
            nsfw: false,
            verified_sfw: false,
            audio_layer: None,
            report_count: None,
        };
        let mut pmods = BTreeMap::new();
        pmods.insert("atlas".into(), peer_desc);
        let _ = engine.process_room_state(
            &[PeerStateWire {
                device_id: friend_lower.clone(),
                roster_heroes: vec!["atlas".into()],
                confirmed_hero: Some("atlas".into()),
                mods: pmods,
            }],
            Instant::now() + Duration::from_secs(2),
        );
        engine
            .handle_ui_command(UiCommand::ReportRoster {
                local_hero_slug: Some("nano".into()),
                players: vec![crate::config::RosterPlayerReport {
                    hero_slug: "atlas".into(),
                    player_name: "RealPlayerName".into(),
                    is_local: false,
                    team: "friendly".into(),
                }],
            })
            .unwrap();
        assert_eq!(
            engine.snapshot().match_state.peers[0].player_name,
            "RealPlayerName"
        );
        engine
            .handle_ui_command(UiCommand::ReportRoster {
                local_hero_slug: Some("nano".into()),
                players: vec![crate::config::RosterPlayerReport {
                    hero_slug: "atlas".into(),
                    player_name: "".into(),
                    is_local: false,
                    team: "friendly".into(),
                }],
            })
            .unwrap();
        assert_eq!(
            engine.snapshot().match_state.peers[0].player_name,
            "RealPlayerName",
            "transient empty roster report must not wipe previously known real player name"
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
