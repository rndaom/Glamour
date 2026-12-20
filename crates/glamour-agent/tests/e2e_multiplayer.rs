#![cfg(target_os = "linux")]

//! End-to-end two-peer integration test covering the entire Glamour pipeline:
//! 1. Compiled Panorama UI embedding (`panorama/dist/files/panorama/scripts/glamour_config.vjs_c`
//!    VRF `DATA` port+token patching + VPK roundtrip).
//! 2. Peer A (Swedish Calico in `addons/`) uploading its isolated hero slice with Ed25519 signature
//!    to a live HTTP/WebSocket sync server implementing `server/src/protocol.ts`.
//! 3. Peer B (vanilla client with FUSE3 `direct_io` mounted + held `O_RDONLY` fd) detecting
//!    `Lobby ... for Match ... created` via `console.log` tailer -> joining match WS room ->
//!    downloading, SHA-256 verifying, safety-checking, and hot-swapping Swedish Calico live on its
//!    held FUSE fd.
//! 4. Peer B sending `SetPeerOverride { hidden: true, muted: true }` through its local Escape-menu
//!    bridge server -> bumping `sound_gen` and reverting the held FUSE fd live back to vanilla.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::DefaultBodyLimit;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use glamour_agent::bridge_http::start_bridge_server;
use glamour_agent::config::{
    BridgeStateSnapshot, PeerStateWire, UiCommand, room_key_for_match,
};
use glamour_agent::engine::GlamourEngine;
use glamour_agent::identity::{DeviceIdentity, random_session_token, sha256_hex};
use glamour_agent::load_panorama_files;
use glamour_agent::log_tailer::{MatchLifecycleEvent, spawn_console_tailer};
use glamour_agent::sync_client::SyncClient;
use glamour_vfs::fuse_fs::GlamourFuseFs;
use glamour_vrf::vpk::VpkArchive;
use glamour_vrf::vrf::VrfResource;
use glamour_vrf::{discover_stock_vpk_path, env_test_vpk_path};
use tokio::sync::{broadcast, mpsc};

#[derive(Default)]
struct MockSyncState {
    slices: HashMap<String, Vec<u8>>,
    uploads: HashMap<String, (usize, Vec<u8>)>,
    rooms: HashMap<String, HashMap<String, PeerStateWire>>,
    room_tx: HashMap<String, broadcast::Sender<String>>,
}

async fn spawn_mock_sync_server() -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let state = Arc::new(RwLock::new(MockSyncState::default()));
    let app = Router::new()
        .route("/v1/resolve-hash", post(mock_resolve_hash))
        .route("/v1/slices/{sha256}", put(mock_put_slice).get(mock_get_slice))
        .route("/v1/match/{match_id}/ws", get(mock_match_ws))
        .route("/v1/slices/{sha}/multipart/init", post(mock_init))
        .route("/v1/slices/{sha}/multipart/test/part/{part}", put(mock_part))
        .route("/v1/slices/{sha}/multipart/test/complete", post(mock_complete))
        .layer(DefaultBodyLimit::max(45 * 1024 * 1024))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, handle)
}

async fn mock_resolve_hash(
    State(st): State<Arc<RwLock<MockSyncState>>>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let sha = body["sha256"].as_str().unwrap_or("");
    let found = st.read().unwrap().slices.contains_key(sha);
    if found {
        Json(serde_json::json!({
            "found": true,
            "entry": {
                "source": "r2",
                "downloadUrl": format!("/v1/slices/{sha}"),
                "nsfw": false,
                "verifiedSfw": false
            }
        }))
    } else {
        Json(serde_json::json!({ "found": false }))
    }
}

async fn mock_put_slice(
    State(st): State<Arc<RwLock<MockSyncState>>>,
    AxumPath(sha256): AxumPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    let pub_key = headers
        .get("X-Glamour-PubKey")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let ts: u64 = headers
        .get("X-Glamour-Ts")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let sig = headers
        .get("X-Glamour-Sig")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    // Verify exact server/src/auth.ts contract (`action = "put_slice"` + SHA-256 + VPK magic).
    if !DeviceIdentity::verify_signature(pub_key, ts, "put_slice", &sha256, sig) {
        return StatusCode::UNAUTHORIZED;
    }
    if sha256_hex(&body) != sha256 {
        return StatusCode::BAD_REQUEST;
    }
    if body.len() > 32 * 1024 * 1024 || !(body.starts_with(&[0x34, 0x12, 0xAA, 0x55]) || glamour_vrf::slice_codec::is_sync_bundle(&body)) {
        return StatusCode::BAD_REQUEST;
    }
    st.write().unwrap().slices.insert(sha256, body.to_vec());
    StatusCode::CREATED
}

async fn mock_get_slice(
    State(st): State<Arc<RwLock<MockSyncState>>>,
    AxumPath(sha256): AxumPath<String>,
) -> impl IntoResponse {
    match st.read().unwrap().slices.get(&sha256).cloned() {
        Some(bytes) => (StatusCode::OK, bytes).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn mock_match_ws(
    State(st): State<Arc<RwLock<MockSyncState>>>,
    AxumPath(match_id): AxumPath<String>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| drive_mock_room(socket, st, match_id))
}

async fn drive_mock_room(
    socket: WebSocket,
    st: Arc<RwLock<MockSyncState>>,
    match_id: String,
) {
    let (mut sender, mut receiver) = socket.split();
    let tx = {
        let mut g = st.write().unwrap();
        g.room_tx
            .entry(match_id.clone())
            .or_insert_with(|| broadcast::channel(32).0)
            .clone()
    };
    let mut rx = tx.subscribe();

    loop {
        tokio::select! {
            Ok(bcast) = rx.recv() => {
                if sender.send(Message::Text(bcast.into())).await.is_err() {
                    break;
                }
            }
            incoming = receiver.next() => {
                let Some(Ok(Message::Text(txt))) = incoming else { break; };
                let Ok(v) = serde_json::from_str::<Value>(&txt) else { continue; };
                if v["type"] == "join" {
                    let pub_key = v["pubKeyHex"].as_str().unwrap_or("");
                    let ts = v["ts"].as_u64().unwrap_or(0);
                    let sig = v["sig"].as_str().unwrap_or("");
                    let match_sha = sha256_hex(match_id.as_bytes());
                    assert!(
                        DeviceIdentity::verify_signature(pub_key, ts, "join", &match_sha, sig),
                        "WS join Ed25519 signature must match server protocol"
                    );
                    let peer = PeerStateWire {
                        device_id: v["deviceId"].as_str().unwrap().to_string(),
                        roster_heroes: serde_json::from_value(v["rosterHeroes"].clone()).unwrap(),
                        confirmed_hero: None,
                        mods: serde_json::from_value(v["mods"].clone()).unwrap(),
                    };
                    let peers_vec: Vec<PeerStateWire> = {
                        let mut g = st.write().unwrap();
                        let room = g.rooms.entry(match_id.clone()).or_default();
                        room.insert(peer.device_id.clone(), peer);
                        room.values().cloned().collect()
                    };
                    let msg = serde_json::json!({
                        "type": "room_state",
                        "matchId": match_id,
                        "peers": peers_vec,
                    })
                    .to_string();
                    let _ = tx.send(msg);
                }
            }
        }
    }
}

#[tokio::test]
async fn two_peer_e2e_panorama_vrf_console_log_ws_fuse_hotswap() {
    let panorama_dist_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../panorama/dist/files");
    let (Some(stock_path), Some(calico_path)) = (
        discover_stock_vpk_path(),
        env_test_vpk_path("GLAMOUR_TEST_SKIN_VPK"),
    ) else {
        eprintln!("Skipping multiplayer test without stock and GLAMOUR_TEST_SKIN_VPK");
        return;
    };
    if !panorama_dist_dir.exists() {
        return;
    }

    let base = std::env::temp_dir().join(format!("glamour_e2e_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();

    // 1. Verify real Panorama `.vjs_c` VRF DATA config injection (port + token).
    let token_b = random_session_token();
    let panorama_files = load_panorama_files(&panorama_dist_dir, 41234, &token_b);
    assert!(
        panorama_files.contains_key("panorama/scripts/glamour_config.vjs_c"),
        "expected compiled glamour_config.vjs_c in panorama/dist/files"
    );
    let cfg_vrf =
        VrfResource::parse(&panorama_files["panorama/scripts/glamour_config.vjs_c"]).unwrap();
    let cfg_data = cfg_vrf
        .blocks
        .iter()
        .find(|b| &b.tag == b"DATA")
        .unwrap();
    let cfg_str = std::str::from_utf8(&cfg_data.data).unwrap();
    assert!(cfg_str.contains("41234"), "bridge port not injected into glamour_config.vjs_c");
    assert!(cfg_str.contains(&token_b), "session token not injected into glamour_config.vjs_c");
    assert!(!cfg_str.contains("__GLAMOUR_PORT__"));
    assert!(!cfg_str.contains("__GLAMOUR_TOKEN__"));

    // 2. Start local mock sync server implementing exact Cloudflare Worker wire protocol.
    let (srv_addr, srv_handle) = spawn_mock_sync_server().await;
    let srv_url = format!("http://{srv_addr}");

    let stock = Arc::new(VpkArchive::open(stock_path).unwrap());

    // 3. Peer A: has Swedish Calico in addons/!
    let peer_a_dir = base.join("peer_a");
    std::fs::create_dir_all(peer_a_dir.join("addons")).unwrap();
    std::fs::create_dir_all(peer_a_dir.join("library")).unwrap();
    std::fs::copy(
        &calico_path,
        peer_a_dir.join("addons/pak01_dir.vpk"),
    )
    .unwrap();

    let id_a = DeviceIdentity::generate();
    let engine_a = GlamourEngine::initialize(
        id_a.clone(),
        Arc::clone(&stock),
        &peer_a_dir.join("addons"),
        &peer_a_dir.join("library"),
        peer_a_dir.join("settings.json"),
        peer_a_dir.join("cache"),
        BTreeMap::new(),
        false,
    )
    .unwrap();
    {
        let mut s = engine_a.settings();
        s.server_url = srv_url.clone();
        s.save(&engine_a.config_path).unwrap();
        // Reload server_url into live engine via a second init or direct setting update:
    }
    // Re-init Peer A with persisted server_url so SyncClient uses srv_url.
    let engine_a = GlamourEngine::initialize(
        id_a,
        Arc::clone(&stock),
        &peer_a_dir.join("addons"),
        &peer_a_dir.join("library"),
        peer_a_dir.join("settings.json"),
        peer_a_dir.join("cache"),
        BTreeMap::new(),
        false,
    )
    .unwrap();
    let sync_a = SyncClient::new(Arc::clone(&engine_a));
    // Peer A uploads its isolated Swedish Calico VPK slice with Ed25519 signature!
    sync_a.sync_local_loadout_to_registry().await;

    // 4. Peer B: vanilla client with compiled Panorama UI embedded + FUSE3 direct_io mounted!
    let peer_b_dir = base.join("peer_b");
    std::fs::create_dir_all(peer_b_dir.join("addons")).unwrap();
    std::fs::create_dir_all(peer_b_dir.join("library")).unwrap();
    let mut cfg_b = glamour_agent::config::GlamourSettings {
        server_url: srv_url.clone(),
        ..Default::default()
    };
    // Trust Peer A explicitly (Public Safe default blocks untrusted anonymous stranger R2 uploads).
    cfg_b.trusted_peers.insert(engine_a.identity.device_id.clone());
    cfg_b.save(&peer_b_dir.join("settings.json")).unwrap();

    let id_b = DeviceIdentity::generate();
    let engine_b = GlamourEngine::initialize(
        id_b,
        Arc::clone(&stock),
        &peer_b_dir.join("addons"),
        &peer_b_dir.join("library"),
        peer_b_dir.join("settings.json"),
        peer_b_dir.join("cache"),
        panorama_files,
        false,
    )
    .unwrap();
    let sync_b = SyncClient::new(Arc::clone(&engine_b));

    let (bridge_addr, bridge_handle) =
        start_bridge_server(Arc::clone(&engine_b), sync_b.clone(), token_b.clone(), 0)
            .await
            .unwrap();

    let mount_b = peer_b_dir.join("glamour_mount");
    let fuse_b = GlamourFuseFs::spawn_mount(Arc::clone(&engine_b.bank), &mount_b).unwrap();

    // Verify Peer B's mounted pak01_dir.vpk embeds our Panorama UI + Calico virtual slot!
    let mounted_vpk = VpkArchive::open(mount_b.join("pak01_dir.vpk")).unwrap();
    assert!(mounted_vpk.contains("panorama/layout/glamour_drawer.vxml_c"));
    assert!(mounted_vpk.contains("soundstacks/soundstack_citadel_8track_parameters.vsndstck_c"));
    let nano_entry = mounted_vpk
        .get("models/heroes_staging/nano/nano_v2/nano.vmdl_c")
        .unwrap();
    let chunk_path = mount_b.join(format!("pak01_{:03}.vpk", nano_entry.archive_index));
    let mut held_fd = File::open(&chunk_path).unwrap();

    let read_nano_rerl = |fd: &mut File| -> Vec<String> {
        fd.seek(SeekFrom::Start(nano_entry.entry_offset as u64))
            .unwrap();
        let mut buf = Vec::with_capacity(nano_entry.preload.len() + nano_entry.entry_length as usize);
        buf.extend_from_slice(&nano_entry.preload);
        let pre = buf.len();
        buf.resize(pre + nano_entry.entry_length as usize, 0);
        fd.read_exact(&mut buf[pre..]).unwrap();
        let vrf = VrfResource::parse(&buf).unwrap();
        vrf.rerl_entries()
            .unwrap()
            .into_iter()
            .map(|e| e.path)
            .collect()
    };

    // Before match: Peer B reads VANILLA Calico!
    assert!(read_nano_rerl(&mut held_fd).iter().all(|p| !p.contains("glamour")));

    // 5. Simulate Deadlock writing `Lobby 999111 for Match 777888 created` to Peer B's console.log!
    let console_log_b = peer_b_dir.join("console.log");
    std::fs::write(&console_log_b, "12/08 10:00:00 boot\n").unwrap();
    let (log_tx, mut log_rx) = mpsc::unbounded_channel();
    let tailer = spawn_console_tailer(console_log_b.clone(), log_tx);

    tokio::time::sleep(Duration::from_millis(60)).await;
    {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&console_log_b)
            .unwrap();
        writeln!(f, "12/08 10:00:05 Lobby 999111 for Match 777888 created").unwrap();
    }

    let ev = tokio::time::timeout(Duration::from_secs(2), log_rx.recv())
        .await
        .expect("console_tailer did not emit MatchFound in time")
        .unwrap();
    let MatchLifecycleEvent::MatchFound { lobby_id, match_id } = ev else {
        panic!("expected MatchFound, got {ev:?}");
    };
    assert_eq!(match_id, "777888");
    assert_eq!(lobby_id, "999111");
    let room_key = room_key_for_match(&match_id, &lobby_id);
    assert_eq!(room_key.len(), 64);

    // Both Peer A and Peer B join Match 777888 using the unguessable (matchId + lobbyId) room key!
    let wait_a = engine_a.on_match_found(match_id.clone());
    let wait_b = engine_b.on_match_found(match_id.clone());
    let (cancel_a_tx, cancel_a_rx) = mpsc::channel(1);
    let (cancel_b_tx, cancel_b_rx) = mpsc::channel(1);

    let sa = sync_a.clone();
    let rk_a = room_key.clone();
    let task_a = tokio::spawn(async move {
        sa.run_match_session(rk_a, wait_a, cancel_a_rx).await;
    });
    let sb = sync_b.clone();
    let rk_b = room_key.clone();
    let task_b = tokio::spawn(async move {
        sb.run_match_session(rk_b, wait_b, cancel_b_rx).await;
    });

    // Wait up to 4s for Peer B to receive Peer A's room_state, download Swedish Calico over HTTP,
    // verify SHA-256 + safety checks, and hot-swap Calico into FUSE!
    let mut loaded = false;
    for _ in 0..80 {
        let snap = engine_b.snapshot();
        if snap
            .match_state
            .peers
            .iter()
            .any(|p| p.hero_slug == "nano" && p.status == "Loaded")
        {
            loaded = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(loaded, "Peer B failed to load Peer A's Swedish Calico within 4s");

    // Read Peer B's ALREADY-OPEN FUSE fd — MUST now serve Peer A's remapped Swedish Calico!
    let refs_after_sync = read_nano_rerl(&mut held_fd);
    assert!(
        refs_after_sync
            .iter()
            .any(|p| p.starts_with("models/glamour/nano/r")),
        "held FUSE fd did not hot-swap to Peer A's Swedish Calico!"
    );

    // 6. Peer B clicks Hide Skin + Mute SFX in Escape menu (via authenticated bridge HTTP POST)!
    let peer_a_id = engine_a.identity.device_id.clone();
    let sound_gen_before = engine_b.snapshot().sound_gen;
    let http = reqwest::Client::new();
    let override_resp = http
        .post(format!("http://{bridge_addr}/api/cmd?token={token_b}"))
        .json(&UiCommand::SetPeerOverride {
            peer_id: peer_a_id,
            hidden: Some(true),
            muted: Some(true),
            trusted: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(override_resp.status(), StatusCode::OK);
    let snap_after: BridgeStateSnapshot = override_resp.json().await.unwrap();
    assert_ne!(
        snap_after.sound_gen, sound_gen_before,
        "muting a peer must bump sound_gen for live mid-match ConVar mute"
    );
    assert_eq!(snap_after.match_state.peers[0].status, "Hidden");

    // Held FUSE fd immediately reverts to vanilla Calico!
    let refs_after_hide = read_nano_rerl(&mut held_fd);
    assert!(
        refs_after_hide.iter().all(|p| !p.contains("glamour")),
        "hiding peer must revert held FUSE fd to vanilla Calico immediately"
    );

    // Clean teardown
    let _ = cancel_a_tx.send(()).await;
    let _ = cancel_b_tx.send(()).await;
    let _ = tokio::time::timeout(Duration::from_secs(2), task_a).await;
    let _ = tokio::time::timeout(Duration::from_secs(2), task_b).await;
    tailer.abort();
    bridge_handle.abort();
    srv_handle.abort();
    engine_b.clear_crash_sentinel();
    drop(held_fd);
    drop(fuse_b);
    let _ = std::fs::remove_dir_all(&base);
}

async fn mock_init(
    State(st): State<Arc<RwLock<MockSyncState>>>,
    AxumPath(sha): AxumPath<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, StatusCode> {
    let size = body["totalBytes"].as_u64().unwrap_or_default() as usize;
    if size == 0 || size > 160 * 1024 * 1024 {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    st.write().unwrap().uploads.insert(sha, (size, Vec::with_capacity(size)));
    Ok(Json(serde_json::json!({"uploadId":"test"})))
}

async fn mock_part(
    State(st): State<Arc<RwLock<MockSyncState>>>,
    AxumPath((sha, part)): AxumPath<(String, usize)>,
    body: Bytes,
) -> Result<Json<Value>, StatusCode> {
    let mut state = st.write().unwrap();
    let (size, data) = state.uploads.get_mut(&sha).ok_or(StatusCode::NOT_FOUND)?;
    const PART: usize = 8 * 1024 * 1024;
    if part != data.len() / PART + 1 || part > 20 || body.len() != PART.min(*size - data.len()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    data.extend_from_slice(&body);
    Ok(Json(serde_json::json!({"partNumber":part, "etag":sha256_hex(&body)})))
}

async fn mock_complete(
    State(st): State<Arc<RwLock<MockSyncState>>>,
    AxumPath(sha): AxumPath<String>,
    Json(body): Json<Value>,
) -> StatusCode {
    let mut state = st.write().unwrap();
    let Some((size, data)) = state.uploads.remove(&sha) else { return StatusCode::NOT_FOUND };
    if size != data.len() || sha256_hex(&data) != sha
        || body["parts"].as_array().map(Vec::len) != Some(size.div_ceil(8 * 1024 * 1024))
    {
        return StatusCode::BAD_REQUEST;
    }
    state.slices.insert(sha, data);
    StatusCode::CREATED
}

#[tokio::test]
async fn full_rem_publishes_resolvable_layers() {
    let (Some(stock), Some(full)) = (env_test_vpk_path("GLAMOUR_TEST_STOCK_VPK"), env_test_vpk_path("GLAMOUR_TEST_FULL_MOD")) else {
        assert!(std::env::var("GLAMOUR_REQUIRE_FIXTURES").as_deref() != Ok("1"),
            "missing GLAMOUR_TEST_STOCK_VPK or GLAMOUR_TEST_FULL_MOD");
        eprintln!("Skipping Rem publish test without both stock and full mod");
        return;
    };
    let stock = Arc::new(VpkArchive::open(stock).unwrap());
    let variant = full.parent().unwrap().join("../full_voice/rem_oalgo_dir.vpk");
    let (addr, server) = spawn_mock_sync_server().await;
    let url = format!("http://{addr}");
    for (index, path) in [full, variant.clone(), variant].into_iter().enumerate() {
        if !path.is_file() {
            assert!(std::env::var("GLAMOUR_REQUIRE_FIXTURES").as_deref() != Ok("1"),
                "missing Rem publish variant {}", path.display());
            eprintln!("Skipping missing variant {}", path.display());
            continue;
        }
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-fixtures").join(random_session_token());
        std::fs::create_dir_all(base.join("addons")).unwrap();
        std::fs::create_dir_all(base.join("library")).unwrap();
        let dest = base.join("addons/rem_dir.vpk");
        if index == 2 {
            // The real voice variant exports just under the cap. Pad a visual entry
            // within its bank capacity to exercise the split at the wire boundary.
            use glamour_vrf::vpk::{VPK_INLINE_ARCHIVE, VpkDirSpec, build_vpk_v2_dir, crc32};
            let archive = VpkArchive::open(path).unwrap();
            let mut specs = Vec::new();
            let mut data = Vec::new();
            for path in archive.entries.keys() {
                let mut bytes = archive.read_entry(path).unwrap();
                if path.ends_with("/familiar_helpinghands_aura_statue.vmdl_c") {
                    bytes.resize(bytes.len() + 3 * 1024 * 1024, 0);
                }
                specs.push(VpkDirSpec {
                    path: path.clone(), crc32: crc32(&bytes), archive_index: VPK_INLINE_ARCHIVE,
                    entry_offset: data.len() as u32, entry_length: bytes.len() as u32,
                });
                data.extend(bytes);
            }
            std::fs::write(dest, build_vpk_v2_dir(&specs, &data).unwrap()).unwrap();
        } else {
            std::fs::copy(path, dest).unwrap();
        }
        glamour_agent::config::GlamourSettings {
            server_url: url.clone(),
            ..Default::default()
        }.save(&base.join("settings.json")).unwrap();
        let engine = GlamourEngine::initialize(
            DeviceIdentity::generate(), stock.clone(), &base.join("addons"), &base.join("library"),
            base.join("settings.json"), base.join("cache"), BTreeMap::new(), false,
        ).unwrap();
        let client = SyncClient::new(engine.clone());
        let expected = engine.active_shareable_loadouts();
        assert!(expected.contains_key("familiar"));
        if index == 0 {
            for (status, message) in [(StatusCode::FORBIDDEN, "Upload failed"), (StatusCode::TOO_MANY_REQUESTS, "rate limited")] {
                let app = Router::new().route("/v1/resolve-hash", post(|| async { Json(serde_json::json!({"found": false})) })).fallback(move || async move { status });
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let failed_url = format!("http://{}", listener.local_addr().unwrap());
                let failed = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
                engine.set_server_url_override(failed_url);
                client.sync_local_loadout_to_registry().await;
                let progress = engine.snapshot().sync_progress.unwrap();
                assert!(!progress.active && progress.label.as_deref().unwrap().contains(message));
                assert!(engine.shareable_local_mods().1.is_empty());
                failed.abort();
            }
            engine.set_server_url_override(url.clone());
        }
        client.sync_local_loadout_to_registry().await;
        let (_, published) = engine.shareable_local_mods();
        assert_eq!(published.len(), expected.len());
        assert!(published.contains_key("familiar"));
        for (slug, desc) in published {
            eprintln!("variant {index} {slug} primary {} audio {:?}", desc.byte_size, desc.audio_layer.as_ref().map(|a| a.byte_size));
            if slug == "familiar" {
                assert!(desc.has_audio && desc.has_visuals);
                if index == 2 {
                    assert!(desc.audio_layer.is_some());
                }
            }
            for sha in std::iter::once(desc.slice_sha256).chain(desc.audio_layer.map(|a| a.slice_sha256)) {
                let resolved: Value = reqwest::Client::new().post(format!("{url}/v1/resolve-hash"))
                    .json(&serde_json::json!({"sha256":sha})).send().await.unwrap().json().await.unwrap();
                assert_eq!(resolved["found"], true);
                let link = format!("{url}{}", resolved["entry"]["downloadUrl"].as_str().unwrap());
                let wire = client.download_verified_slice(&link).await.unwrap();
                assert_eq!(sha256_hex(&wire), sha);
            }
        }
        std::fs::remove_dir_all(base).unwrap();
    }
    server.abort();
}
