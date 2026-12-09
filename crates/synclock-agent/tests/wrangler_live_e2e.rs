//! Live two-agent integration test against the REAL Cloudflare Worker (`server/`) running
//! locally under `wrangler dev --local` (real `workerd`, SQLite Durable Object `MatchRoom`,
//! local R2 bucket, local KV namespace, and WebCrypto Ed25519 verification).
//!
//! Verifies end-to-end across Rust (`synclock-agent`) <-> TypeScript (`server/`):
//! 1. `GET /health` and `GET /bridge.html` served live by `workerd`.
//! 2. Peer A (Swedish Calico in `addons/`) signing and uploading its ~32 MiB hero slice
//!    to `PUT /v1/slices/:sha256` on the real Worker + R2 + KV.
//! 3. Peer B (vanilla client with FUSE3 `direct_io` + held `O_RDONLY` fd) joining the real
//!    Durable Object `MatchRoom` WS (`GET /v1/match/<roomKey>/ws`), seeing Peer A initially
//!    blocked under default `Public Safe` mode (`Blocked: Unverified Upload`), then clicking
//!    Allow (`SetPeerOverride { trusted: Some(true) }`) over its local bridge HTTP server ->
//!    triggering immediate download from real R2, SHA-256 + hardened VTEX/VMDL validation,
//!    and live hot-swap on the held FUSE fd.
//! 4. Peer B clicking Hide Skin + Mute SFX -> reverting the held FUSE fd back to vanilla.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use synclock_agent::bridge_http::start_bridge_server;
use synclock_agent::config::{
    BridgeStateSnapshot, RosterPlayerReport, SynclockSettings, UiCommand, room_key_for_match,
};
use synclock_agent::engine::SynclockEngine;
use synclock_agent::identity::{DeviceIdentity, random_session_token};
use synclock_agent::sync_client::SyncClient;
use synclock_vfs::fuse_fs::SynclockFuseFs;
use synclock_vrf::vpk::VpkArchive;
use synclock_vrf::vrf::VrfResource;
use tokio::sync::mpsc;

const DEADLOCK_STOCK_VPK: &str =
    "/mnt/fast/SteamLibrary/steamapps/common/Deadlock/game/citadel/pak01_dir.vpk";
const SWEDISH_CALICO_VPK: &str =
    "/home/random/Projects/GameDev/mods/deadlock/swedish-calico/build/pak01_dir.vpk";

fn pick_free_port() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.local_addr().unwrap().port()
}

struct WranglerGuard {
    child: Child,
}

impl Drop for WranglerGuard {
    fn drop(&mut self) {
        let pid = self.child.id();
        #[cfg(unix)]
        {
            // Terminate the entire wrangler + workerd process group cleanly.
            let _ = Command::new("kill")
                .args(["-TERM", &format!("-{pid}")])
                .status();
            std::thread::sleep(Duration::from_millis(200));
            let _ = Command::new("kill")
                .args(["-KILL", &format!("-{pid}")])
                .status();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_wrangler_dev(server_dir: &Path, persist_dir: &Path, port: u16) -> WranglerGuard {
    let wrangler_bin = server_dir.join("node_modules/.bin/wrangler");
    let insp_port = pick_free_port();
    let mut cmd = Command::new(wrangler_bin);
    cmd.current_dir(server_dir)
        .args([
            "dev",
            "--local",
            "--ip",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--inspector-port",
            &insp_port.to_string(),
            "--persist-to",
            &persist_dir.to_string_lossy(),
            "--show-interactive-dev-session=false",
            "--log-level",
            "warn",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let child = cmd.spawn().expect("failed to spawn wrangler dev");
    WranglerGuard { child }
}

#[tokio::test]
async fn two_agents_sync_real_swedish_calico_through_live_wrangler_worker() {
    let server_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../server");
    let wrangler_bin = server_dir.join("node_modules/.bin/wrangler");
    if !wrangler_bin.exists()
        || !Path::new(DEADLOCK_STOCK_VPK).exists()
        || !Path::new(SWEDISH_CALICO_VPK).exists()
    {
        return;
    }

    let base = std::env::temp_dir().join(format!("synclock_wrangler_e2e_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let persist_dir = base.join("wrangler_state");
    std::fs::create_dir_all(&persist_dir).unwrap();

    let port = pick_free_port();
    let srv_url = format!("http://127.0.0.1:{port}");
    let _wrangler = spawn_wrangler_dev(&server_dir, &persist_dir, port);

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    // 1. Wait up to 20s for real `workerd` Worker to come up and verify /health + /bridge.html.
    let mut ready = false;
    for _ in 0..80 {
        if let Ok(resp) = http.get(format!("{srv_url}/health")).send().await
            && resp.status().is_success()
        {
            let body: serde_json::Value = resp.json().await.unwrap_or_default();
            if body["ok"] == true && body["service"] == "synclock-server" {
                ready = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(ready, "wrangler dev did not become healthy at {srv_url}/health within 20s");

    let bridge_resp = http
        .get(format!("{srv_url}/bridge.html"))
        .send()
        .await
        .unwrap();
    assert_eq!(bridge_resp.status(), reqwest::StatusCode::OK);
    let bridge_html = bridge_resp.text().await.unwrap();
    assert!(
        bridge_html.contains("SYNCLOCK_READY"),
        "Worker /bridge.html must serve canonical Panorama bridge page"
    );

    let stock = Arc::new(VpkArchive::open(DEADLOCK_STOCK_VPK).unwrap());

    // 2. Peer A: Swedish Calico installed in addons/ -> uploads ~32 MiB slice to real Worker R2 + KV.
    let peer_a_dir = base.join("peer_a");
    std::fs::create_dir_all(peer_a_dir.join("addons")).unwrap();
    std::fs::create_dir_all(peer_a_dir.join("library")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(SWEDISH_CALICO_VPK, peer_a_dir.join("addons/pak01_dir.vpk"))
        .unwrap();
    #[cfg(not(unix))]
    std::fs::copy(SWEDISH_CALICO_VPK, peer_a_dir.join("addons/pak01_dir.vpk")).unwrap();

    let mut cfg_a = SynclockSettings {
        server_url: srv_url.clone(),
        ..Default::default()
    };
    // Start Calico on vanilla so switching to Swedish Calico via bridge HTTP proves live background
    // re-upload (`SelectLocalMod` -> `SyncClient::sync_hero_loadout` -> real Worker R2 + KV)!
    cfg_a.local_selected_skin.insert("nano".into(), None);
    cfg_a.save(&peer_a_dir.join("settings.json")).unwrap();

    let engine_a = SynclockEngine::initialize(
        DeviceIdentity::generate(),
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
    let token_a = random_session_token();
    let (bridge_addr_a, bridge_handle_a) =
        start_bridge_server(Arc::clone(&engine_a), sync_a.clone(), token_a.clone(), 0)
            .await
            .unwrap();

    let sc_mod_id = engine_a
        .snapshot()
        .local_heroes
        .into_iter()
        .find(|h| h.slug == "nano")
        .unwrap()
        .installed_mods[0]
        .id
        .clone();

    let select_a_resp = http
        .post(format!("http://{bridge_addr_a}/api/cmd?token={token_a}"))
        .json(&UiCommand::SelectLocalMod {
            hero_slug: "nano".into(),
            mod_id: Some(sc_mod_id),
            slot: Some("skin".into()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(select_a_resp.status(), StatusCode::OK);

    // Wait for the spawned background `sync_hero_loadout("nano")` task to upload & register the ~32 MiB slice!
    let mut uploaded_sha = None;
    for _ in 0..160 {
        let (_roster_a, mods_a) = engine_a.shareable_local_mods();
        if let Some(desc) = mods_a.get("nano") {
            let resolve_resp: serde_json::Value = http
                .post(format!("{srv_url}/v1/resolve-hash"))
                .json(&serde_json::json!({ "sha256": desc.slice_sha256 }))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if resolve_resp["found"] == true {
                uploaded_sha = Some(desc.slice_sha256.clone());
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        uploaded_sha.is_some(),
        "SelectLocalMod live background upload must index Peer A's ~32 MiB Swedish Calico slice in real Worker KV"
    );

    // 3. Peer B: vanilla client with default Public Safe mode (`allow_stranger_uploads = false`),
    //    real FUSE3 direct_io mount, and held O_RDONLY fd!
    let peer_b_dir = base.join("peer_b");
    std::fs::create_dir_all(peer_b_dir.join("addons")).unwrap();
    std::fs::create_dir_all(peer_b_dir.join("library")).unwrap();
    let cfg_b = SynclockSettings {
        server_url: srv_url.clone(),
        ..Default::default()
    };
    cfg_b.save(&peer_b_dir.join("settings.json")).unwrap();

    let engine_b = SynclockEngine::initialize(
        DeviceIdentity::generate(),
        Arc::clone(&stock),
        &peer_b_dir.join("addons"),
        &peer_b_dir.join("library"),
        peer_b_dir.join("settings.json"),
        peer_b_dir.join("cache"),
        BTreeMap::new(),
        false,
    )
    .unwrap();
    let sync_b = SyncClient::new(Arc::clone(&engine_b));
    let token_b = random_session_token();
    let (bridge_addr, bridge_handle) =
        start_bridge_server(Arc::clone(&engine_b), sync_b.clone(), token_b.clone(), 0)
            .await
            .unwrap();

    let mount_b = peer_b_dir.join("synclock_mount");
    let fuse_b = SynclockFuseFs::spawn_mount(Arc::clone(&engine_b.bank), &mount_b).unwrap();

    let mounted_vpk = VpkArchive::open(mount_b.join("pak01_dir.vpk")).unwrap();
    let nano_entry = mounted_vpk
        .get("models/heroes_staging/nano/nano_v2/nano.vmdl_c")
        .unwrap();
    let chunk_path = mount_b.join(format!("pak01_{:03}.vpk", nano_entry.archive_index));
    let mut held_fd = File::open(&chunk_path).unwrap();

    let read_nano_rerl = |fd: &mut File| -> Vec<String> {
        fd.seek(SeekFrom::Start(nano_entry.entry_offset as u64))
            .unwrap();
        let mut buf = vec![0u8; nano_entry.entry_length as usize];
        fd.read_exact(&mut buf).unwrap();
        let vrf = VrfResource::parse(&buf).unwrap();
        vrf.rerl_entries()
            .unwrap()
            .into_iter()
            .map(|e| e.path)
            .collect()
    };
    assert!(read_nano_rerl(&mut held_fd).iter().all(|p| !p.contains("synclock")));

    // 4. Both peers join the SAME real Durable Object MatchRoom using the unguessable room key!
    let match_id = "888777666";
    let lobby_id = "111222333";
    let room_key = room_key_for_match(match_id, lobby_id);

    let wait_a = engine_a.on_match_found(match_id.into());
    let wait_b = engine_b.on_match_found(match_id.into());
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

    // Under default Public Safe mode, Peer B sees Peer A in MatchRoom as "Blocked: Unverified Upload".
    let mut saw_unverified = false;
    for _ in 0..80 {
        let snap = engine_b.snapshot();
        if snap
            .match_state
            .peers
            .iter()
            .any(|p| p.hero_slug == "nano" && p.status == "Blocked: Unverified Upload")
        {
            saw_unverified = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        saw_unverified,
        "Peer B must receive Peer A from real MatchRoom DO as Blocked: Unverified Upload"
    );

    // 4b. Peer A's Panorama reports local hero `nano` -> SyncClient forwards `hero_confirmed` over WS ->
    //     real MatchRoom Durable Object broadcasts `confirmedHero: "nano"` -> Peer B receives it cleanly!
    let peer_a_id = engine_a.identity.device_id.clone();
    assert_eq!(
        engine_b.peer_confirmed_hero(&peer_a_id),
        None,
        "Peer A should not have a confirmed hero before ReportRoster"
    );
    let roster_resp_a = http
        .post(format!("http://{bridge_addr_a}/api/cmd?token={token_a}"))
        .json(&UiCommand::ReportRoster {
            local_hero_slug: Some("nano".into()),
            players: vec![RosterPlayerReport {
                hero_slug: "nano".into(),
                player_name: "PeerACalico".into(),
                is_local: true,
                team: "ally".into(),
            }],
        })
        .send()
        .await
        .unwrap();
    assert_eq!(roster_resp_a.status(), StatusCode::OK);

    let mut saw_confirmed = false;
    for _ in 0..80 {
        if engine_b.peer_confirmed_hero(&peer_a_id).as_deref() == Some("nano") {
            saw_confirmed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        saw_confirmed,
        "Peer B must receive Peer A's confirmedHero: \"nano\" via real MatchRoom Durable Object"
    );

    // 5. Peer B clicks "Allow" in Escape menu (`SetPeerOverride { trusted: Some(true) }`) ->
    //    bridge_http immediately triggers SyncClient download from real Worker R2 + live FUSE swap!
    let trust_resp = http
        .post(format!("http://{bridge_addr}/api/cmd?token={token_b}"))
        .json(&UiCommand::SetPeerOverride {
            peer_id: peer_a_id.clone(),
            hidden: None,
            muted: None,
            trusted: Some(true),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(trust_resp.status(), StatusCode::OK);

    let mut loaded = false;
    for _ in 0..160 {
        let snap = engine_b.snapshot();
        if snap
            .match_state
            .peers
            .iter()
            .any(|p| p.hero_slug == "nano" && p.status == "Loaded" && p.trusted)
        {
            loaded = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        loaded,
        "Allowing Peer A must download Swedish Calico from real Worker R2 and load it cleanly"
    );

    let refs_after_trust = read_nano_rerl(&mut held_fd);
    assert!(
        refs_after_trust
            .iter()
            .any(|p| p.starts_with("models/synclock/nano/r")),
        "held FUSE fd must now serve Peer A's Swedish Calico fetched from real wrangler dev R2!"
    );

    // 6. Peer B clicks Hide Skin + Mute SFX -> held FUSE fd immediately reverts to vanilla!
    let hide_resp = http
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
    assert_eq!(hide_resp.status(), StatusCode::OK);
    let snap_after: BridgeStateSnapshot = hide_resp.json().await.unwrap();
    assert_eq!(snap_after.match_state.peers[0].status, "Hidden");

    let refs_after_hide = read_nano_rerl(&mut held_fd);
    assert!(
        refs_after_hide.iter().all(|p| !p.contains("synclock")),
        "hiding Peer A must revert held FUSE fd to vanilla immediately"
    );

    // Clean teardown
    let _ = cancel_a_tx.send(()).await;
    let _ = cancel_b_tx.send(()).await;
    let _ = tokio::time::timeout(Duration::from_secs(2), task_a).await;
    let _ = tokio::time::timeout(Duration::from_secs(2), task_b).await;
    bridge_handle_a.abort();
    bridge_handle.abort();
    engine_b.clear_crash_sentinel();
    drop(held_fd);
    drop(fuse_b);
    drop(_wrangler);
    let _ = std::fs::remove_dir_all(&base);
}
