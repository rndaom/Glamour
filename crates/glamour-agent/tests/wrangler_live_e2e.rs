#![cfg(target_os = "linux")]

//! Live two-agent integration test against the REAL Cloudflare Worker (`server/`) running
//! locally under `wrangler dev --local` (real `workerd`, SQLite Durable Object `MatchRoom`,
//! local R2 bucket, local KV namespace, and WebCrypto Ed25519 verification).
//!
//! Verifies end-to-end across Rust (`glamour-agent`) <-> TypeScript (`server/`):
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
use glamour_agent::bridge_http::start_bridge_server;
use glamour_agent::config::{
    BridgeStateSnapshot, RosterPlayerReport, GlamourSettings, UiCommand, room_key_for_match,
};
use glamour_agent::engine::GlamourEngine;
use glamour_agent::identity::{DeviceIdentity, random_session_token};
use glamour_agent::sync_client::SyncClient;
use glamour_vfs::fuse_fs::GlamourFuseFs;
use glamour_vrf::vpk::VpkArchive;
use glamour_vrf::vrf::VrfResource;
use glamour_vrf::{discover_stock_vpk_path, env_test_vpk_path};
use tokio::sync::mpsc;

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
    let (Some(stock_path), Some(calico_path)) = (
        discover_stock_vpk_path(),
        env_test_vpk_path("GLAMOUR_TEST_SKIN_VPK"),
    ) else {
        return;
    };
    if !wrangler_bin.exists() {
        return;
    }

    let base = std::env::temp_dir().join(format!("glamour_wrangler_e2e_{}", std::process::id()));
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
            if body["ok"] == true && body["service"] == "glamour-server" {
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
        bridge_html.contains("GLAMOUR_READY"),
        "Worker /bridge.html must serve canonical Panorama bridge page"
    );

    let stock = Arc::new(VpkArchive::open(stock_path).unwrap());

    // 2. Peer A: Swedish Calico installed in addons/ -> uploads ~32 MiB slice to real Worker R2 + KV.
    let peer_a_dir = base.join("peer_a");
    std::fs::create_dir_all(peer_a_dir.join("addons")).unwrap();
    std::fs::create_dir_all(peer_a_dir.join("library")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&calico_path, peer_a_dir.join("addons/pak01_dir.vpk"))
        .unwrap();
    #[cfg(not(unix))]
    std::fs::copy(&calico_path, peer_a_dir.join("addons/pak01_dir.vpk")).unwrap();

    let mut cfg_a = GlamourSettings {
        server_url: srv_url.clone(),
        ..Default::default()
    };
    // Start Calico on vanilla so switching to Swedish Calico via bridge HTTP proves live background
    // re-upload (`SelectLocalMod` -> `SyncClient::sync_hero_loadout` -> real Worker R2 + KV)!
    cfg_a.local_selected_skin.insert("nano".into(), None);
    cfg_a.save(&peer_a_dir.join("settings.json")).unwrap();

    let engine_a = GlamourEngine::initialize(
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
    let cfg_b = GlamourSettings {
        server_url: srv_url.clone(),
        ..Default::default()
    };
    cfg_b.save(&peer_b_dir.join("settings.json")).unwrap();

    let engine_b = GlamourEngine::initialize(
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

    let mount_b = peer_b_dir.join("glamour_mount");
    let fuse_b = GlamourFuseFs::spawn_mount(Arc::clone(&engine_b.bank), &mount_b).unwrap();

    let mounted_vpk = VpkArchive::open(mount_b.join("pak01_dir.vpk")).unwrap();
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
    assert!(read_nano_rerl(&mut held_fd).iter().all(|p| !p.contains("glamour")));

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
            .any(|p| p.starts_with("models/glamour/nano/r")),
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
        refs_after_hide.iter().all(|p| !p.contains("glamour")),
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

#[tokio::test]
async fn two_agents_sync_zstd_multipart_bundle_through_live_wrangler_worker() {
    use glamour_agent::config::{HeroModDescriptor, PeerStateWire};
    use glamour_agent::identity::sha256_hex;
    use glamour_agent::sync_client::{MULTIPART_PART_BYTES, PeerFetchSource};
    use glamour_vrf::slice_codec::encode_sync_zstd;

    let server_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../server");
    let wrangler_bin = server_dir.join("node_modules/.bin/wrangler");
    let (Some(stock_path), Some(calico_path)) = (
        discover_stock_vpk_path(),
        env_test_vpk_path("GLAMOUR_TEST_SKIN_VPK"),
    ) else {
        return;
    };
    if !wrangler_bin.exists() {
        return;
    }

    let base = std::env::temp_dir().join(format!(
        "glamour_wrangler_multipart_e2e_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&base);
    let persist_dir = base.join("wrangler_state");
    std::fs::create_dir_all(&persist_dir).unwrap();

    let port = pick_free_port();
    let srv_url = format!("http://127.0.0.1:{port}");
    let _wrangler = spawn_wrangler_dev(&server_dir, &persist_dir, port);

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap();

    let mut ready = false;
    for _ in 0..80 {
        if let Ok(resp) = http.get(format!("{srv_url}/health")).send().await
            && resp.status().is_success()
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(ready, "wrangler dev did not become healthy at {srv_url}/health within 20s");

    let stock = Arc::new(VpkArchive::open(stock_path).unwrap());

    // 1. Peer A: compress Swedish Calico (~32 MiB raw) into a SYNC v1 zstd bundle and upload via
    //    real chunked R2 multipart upload (8 MiB parts) to real `workerd` + R2 + KV + DigestStream.
    let peer_a_dir = base.join("peer_a");
    std::fs::create_dir_all(peer_a_dir.join("addons")).unwrap();
    std::fs::create_dir_all(peer_a_dir.join("library")).unwrap();
    let cfg_a = GlamourSettings {
        server_url: srv_url.clone(),
        ..Default::default()
    };
    cfg_a.save(&peer_a_dir.join("settings.json")).unwrap();
    let engine_a = GlamourEngine::initialize(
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

    let raw_vpk = std::fs::read(&calico_path).unwrap();
    let raw_vpk_sha = sha256_hex(&raw_vpk);
    let sync_bundle = encode_sync_zstd(&raw_vpk).unwrap();
    assert!(
        sync_bundle.len() > MULTIPART_PART_BYTES,
        "expected SYNC bundle > 8 MiB to exercise multi-part R2 upload, got {} bytes",
        sync_bundle.len()
    );
    let wire_sha = sha256_hex(&sync_bundle);

    let ok = sync_a
        .upload_slice_multipart(
            &srv_url,
            &wire_sha,
            &sync_bundle,
            MULTIPART_PART_BYTES,
            "nano",
            "Swedish Calico SYNC Zstd",
            true,
            false,
            true,
        )
        .await;
    assert!(ok, "chunked R2 multipart upload of SYNC v1 zstd bundle must succeed against live wrangler");

    let resolve_resp: serde_json::Value = http
        .post(format!("{srv_url}/v1/resolve-hash"))
        .json(&serde_json::json!({ "sha256": wire_sha }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resolve_resp["found"], true);
    assert_eq!(resolve_resp["entry"]["byteSize"], sync_bundle.len() as u64);

    // 2. Peer B: download SYNC v1 zstd bundle from real R2, verify wire SHA-256, decompress with
    //    bounded streaming decoder, validate VPK/VTEX/VMDL, and apply live!
    let peer_b_dir = base.join("peer_b");
    std::fs::create_dir_all(peer_b_dir.join("addons")).unwrap();
    std::fs::create_dir_all(peer_b_dir.join("library")).unwrap();
    let cfg_b = GlamourSettings {
        server_url: srv_url.clone(),
        allow_stranger_uploads: true,
        allow_stranger_custom_skins: true,
        allow_stranger_custom_audio: true,
        ..Default::default()
    };
    cfg_b.save(&peer_b_dir.join("settings.json")).unwrap();
    let engine_b = GlamourEngine::initialize(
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

    let desc = HeroModDescriptor {
        hero_slug: "nano".into(),
        slice_sha256: wire_sha.clone(),
        source: "r2".into(),
        gb_mod_id: None,
        gb_file_id: None,
        download_url: Some(format!("/v1/slices/{wire_sha}")),
        display_name: "Swedish Calico SYNC Zstd".into(),
        byte_size: sync_bundle.len() as u64,
        has_visuals: true,
        has_audio: false,
        nsfw: false,
        verified_sfw: false,
        audio_layer: None,
        report_count: None,
    };

    let _ = engine_b.on_match_found("555444333".into());
    let mut peer_mods = BTreeMap::new();
    peer_mods.insert("nano".into(), desc.clone());
    let needed = engine_b.process_room_state(
        &[PeerStateWire {
            device_id: engine_a.identity.device_id.clone(),
            roster_heroes: vec!["nano".into()],
            confirmed_hero: Some("nano".into()),
            mods: peer_mods.clone(),
        }],
        std::time::Instant::now() + Duration::from_secs(10),
    );
    assert_eq!(needed.len(), 1);

    let first_outcome = sync_b
        .fetch_and_apply_peer_mod_result(&srv_url, "nano", &desc)
        .await
        .expect("Peer B must download, decode SYNC zstd, verify, and apply peer mod");
    assert_eq!(first_outcome.source, PeerFetchSource::DirectR2);
    assert_eq!(first_outcome.applied_sha256, raw_vpk_sha);
    assert_eq!(engine_b.snapshot().match_state.peers[0].status, "Loaded");

    // 3. Second match with the exact same wire hash hits LocalDerivedCache without re-downloading!
    let _ = engine_b.on_match_found("555444334".into());
    let _ = engine_b.process_room_state(
        &[PeerStateWire {
            device_id: engine_a.identity.device_id.clone(),
            roster_heroes: vec!["nano".into()],
            confirmed_hero: Some("nano".into()),
            mods: peer_mods,
        }],
        std::time::Instant::now() + Duration::from_secs(10),
    );
    let cached_outcome = sync_b
        .fetch_and_apply_peer_mod_result(&srv_url, "nano", &desc)
        .await
        .expect("second match must hit derived disk cache for decoded SYNC bundle");
    assert_eq!(cached_outcome.source, PeerFetchSource::LocalDerivedCache);
    assert_eq!(cached_outcome.applied_sha256, raw_vpk_sha);

    // 4. If a real >40 MiB 4K skin (`pak29_dir.vpk` Marionette, 55.98 MiB) is installed locally,
    //    verify full zero-config `sync_local_loadout_to_registry` auto-compresses, multipart-uploads,
    //    clears UiSyncProgress, and Peer B downloads + loads the >40 MiB 4K skin end-to-end!
    if let Some(citadel) = glamour_vrf::discover_deadlock_citadel_dir() {
        let marionette = citadel.join("addons/pak29_dir.vpk");
        if marionette.is_file()
            && std::fs::metadata(&marionette).is_ok_and(|m| m.len() > 40 * 1024 * 1024)
        {
            let peer_4k_dir = base.join("peer_4k");
            std::fs::create_dir_all(peer_4k_dir.join("addons")).unwrap();
            std::fs::create_dir_all(peer_4k_dir.join("library")).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(&marionette, peer_4k_dir.join("addons/pak01_dir.vpk"))
                .unwrap();
            let cfg_4k = GlamourSettings {
                server_url: srv_url.clone(),
                ..Default::default()
            };
            cfg_4k.save(&peer_4k_dir.join("settings.json")).unwrap();
            let engine_4k = GlamourEngine::initialize(
                DeviceIdentity::generate(),
                Arc::clone(&stock),
                &peer_4k_dir.join("addons"),
                &peer_4k_dir.join("library"),
                peer_4k_dir.join("settings.json"),
                peer_4k_dir.join("cache"),
                BTreeMap::new(),
                false,
            )
            .unwrap();
            let sync_4k = SyncClient::new(Arc::clone(&engine_4k));
            sync_4k.sync_local_loadout_to_registry().await;
            assert!(
                engine_4k.snapshot().sync_progress.is_none(),
                "sync_progress must clear after sync_local_loadout_to_registry finishes"
            );
            let (_, published_4k) = engine_4k.shareable_local_mods();
            let (hero_slug, desc_4k) = published_4k
                .into_iter()
                .next()
                .expect(">40 MiB 4K skin must be published online via zstd + multipart");
            assert!(
                desc_4k.byte_size < 45 * 1024 * 1024,
                "expected zstd-compressed Marionette wire size < 45 MiB, got {}",
                desc_4k.byte_size
            );

            // Peer B fetches & applies the real >40 MiB 4K skin cleanly!
            let _ = engine_b.on_match_found("555444335".into());
            let mut mods_4k = BTreeMap::new();
            mods_4k.insert(hero_slug.clone(), desc_4k.clone());
            let _ = engine_b.process_room_state(
                &[PeerStateWire {
                    device_id: engine_4k.identity.device_id.clone(),
                    roster_heroes: vec![hero_slug.clone()],
                    confirmed_hero: Some(hero_slug.clone()),
                    mods: mods_4k,
                }],
                std::time::Instant::now() + Duration::from_secs(15),
            );
            let out_4k = sync_b
                .fetch_and_apply_peer_mod_result(&srv_url, &hero_slug, &desc_4k)
                .await
                .expect("Peer B must download, decode, validate, and apply real >40 MiB 4K skin");
            assert_eq!(out_4k.source, PeerFetchSource::DirectR2);
            assert!(
                engine_b
                    .snapshot()
                    .match_state
                    .peers
                    .iter()
                    .any(|p| p.hero_slug == hero_slug && p.status == "Loaded"),
                "Peer B must reach Loaded status for >40 MiB 4K skin"
            );
        }
    }

    engine_b.clear_crash_sentinel();
    drop(_wrangler);
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn multi_mod_46_hero_peer_join_and_4002_replace_through_real_workerd() {
    use futures_util::{SinkExt, StreamExt};
    use glamour_agent::identity::sha256_hex;
    use tokio_tungstenite::tungstenite::Message;

    let server_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../server");
    let wrangler_bin = server_dir.join("node_modules/.bin/wrangler");
    if !wrangler_bin.exists() {
        return;
    }

    let base = std::env::temp_dir().join(format!(
        "glamour_wrangler_46hero_e2e_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&base);
    let persist_dir = base.join("wrangler_state");
    std::fs::create_dir_all(&persist_dir).unwrap();

    let port = pick_free_port();
    let srv_url = format!("http://127.0.0.1:{port}");
    let ws_base = format!("ws://127.0.0.1:{port}");
    let _wrangler = spawn_wrangler_dev(&server_dir, &persist_dir, port);

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    let mut ready = false;
    for _ in 0..80 {
        if let Ok(resp) = http.get(format!("{srv_url}/health")).send().await
            && resp.status().is_success()
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(
        ready,
        "wrangler dev did not become healthy at {srv_url}/health within 20s"
    );

    // Build a 46-hero mod map (~16 KiB serialized JSON — 8x larger than Cloudflare's 2,048-byte
    // `ws.serializeAttachment()` cap!) to prove SRV-C1 passes against REAL `workerd`!
    let mut mods_map = serde_json::Map::new();
    let mut roster_heroes = Vec::with_capacity(46);
    for i in 0..46u32 {
        let slug = if i == 0 {
            "nano".to_string()
        } else {
            format!("hero_{i:02}")
        };
        roster_heroes.push(slug.clone());
        let sha = sha256_hex(format!("synthetic-hero-slice-{i}").as_bytes());
        mods_map.insert(
            slug.clone(),
            serde_json::json!({
                "heroSlug": slug,
                "sliceSha256": sha,
                "source": "r2",
                "displayName": format!("Custom Hero Mod #{i:02} Full Skin+SFX Pack"),
                "byteSize": 2_048_000u64 + (i as u64) * 1024,
                "hasVisuals": true,
                "hasAudio": true,
                "nsfw": false,
                "verifiedSfw": false
            }),
        );
    }
    let serialized_mods_len = serde_json::to_string(&mods_map).unwrap().len();
    assert!(
        serialized_mods_len > 10_000,
        "46-hero mod map must exceed 2,048-byte attachment cap by wide margin (got {serialized_mods_len} B)"
    );

    let room_key = room_key_for_match("777460460", "888460460");
    let ws_url = format!("{ws_base}/v1/match/{room_key}/ws");

    // Peer A joins with 46 mods.
    let id_a = DeviceIdentity::generate();
    let (ts_a, sig_a) = id_a.sign_request("join", &sha256_hex(room_key.as_bytes()));
    let join_a = serde_json::json!({
        "type": "join",
        "deviceId": id_a.device_id,
        "pubKeyHex": id_a.pub_key_hex,
        "ts": ts_a,
        "sig": sig_a,
        "rosterHeroes": roster_heroes,
        "mods": mods_map,
    });
    let (mut ws_a, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    ws_a.send(Message::Text(join_a.to_string().into()))
        .await
        .unwrap();

    let first_msg_a = tokio::time::timeout(Duration::from_secs(5), ws_a.next())
        .await
        .expect("Peer A must receive room_state for 46-hero join from real workerd")
        .unwrap()
        .unwrap()
        .into_text()
        .unwrap();
    let state_a: serde_json::Value = serde_json::from_str(&first_msg_a).unwrap();
    assert_eq!(state_a["type"], "room_state");
    assert_eq!(state_a["peers"].as_array().unwrap().len(), 1);
    assert_eq!(
        state_a["peers"][0]["mods"].as_object().unwrap().len(),
        46,
        "real workerd MatchRoom DO must persist and broadcast all 46 hero mods without hitting 2048 B attachment limit"
    );

    // Peer B joins the same room and sees Peer A's complete 46-hero loadout!
    let id_b = DeviceIdentity::generate();
    let (ts_b, sig_b) = id_b.sign_request("join", &sha256_hex(room_key.as_bytes()));
    let join_b = serde_json::json!({
        "type": "join",
        "deviceId": id_b.device_id,
        "pubKeyHex": id_b.pub_key_hex,
        "ts": ts_b,
        "sig": sig_b,
        "rosterHeroes": [],
        "mods": {},
    });
    let (mut ws_b, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    ws_b.send(Message::Text(join_b.to_string().into()))
        .await
        .unwrap();

    let first_msg_b = tokio::time::timeout(Duration::from_secs(5), ws_b.next())
        .await
        .expect("Peer B must receive room_state with Peer A's 46 mods")
        .unwrap()
        .unwrap()
        .into_text()
        .unwrap();
    let state_b: serde_json::Value = serde_json::from_str(&first_msg_b).unwrap();
    assert_eq!(state_b["type"], "room_state");
    let peer_a_view = state_b["peers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["deviceId"].as_str() == Some(id_a.device_id.as_str()))
        .expect("Peer B must see Peer A in room_state");
    assert_eq!(peer_a_view["mods"].as_object().unwrap().len(), 46);

    // Peer A sends hero_confirmed: "nano" -> Peer B observes confirmedHero: "nano"!
    ws_a.send(Message::Text(
        serde_json::json!({ "type": "hero_confirmed", "heroSlug": "nano" })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let mut saw_confirmed = false;
    for _ in 0..5 {
        let msg = tokio::time::timeout(Duration::from_secs(5), ws_b.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_text()
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&msg).unwrap();
        if v["type"] == "room_state"
            && v["peers"].as_array().unwrap().iter().any(|p| {
                p["deviceId"].as_str() == Some(id_a.device_id.as_str())
                    && p["confirmedHero"].as_str() == Some("nano")
            })
        {
            saw_confirmed = true;
            break;
        }
    }
    assert!(saw_confirmed, "Peer B must observe Peer A's confirmedHero: nano");

    // Duplicate connection from Peer A with same deviceId -> real workerd closes old ws_a with code 4002!
    let (ts_a2, sig_a2) = id_a.sign_request("join", &sha256_hex(room_key.as_bytes()));
    let join_a2 = serde_json::json!({
        "type": "join",
        "deviceId": id_a.device_id,
        "pubKeyHex": id_a.pub_key_hex,
        "ts": ts_a2,
        "sig": sig_a2,
        "rosterHeroes": ["nano"],
        "mods": {},
    });
    let (mut ws_a2, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    ws_a2
        .send(Message::Text(join_a2.to_string().into()))
        .await
        .unwrap();

    let mut saw_close_4002 = false;
    for _ in 0..8 {
        match tokio::time::timeout(Duration::from_secs(5), ws_a.next()).await {
            Ok(Some(Ok(Message::Close(Some(frame))))) => {
                if u16::from(frame.code) == 4002 {
                    saw_close_4002 = true;
                    break;
                }
            }
            Ok(Some(Ok(_))) => continue,
            _ => break,
        }
    }
    assert!(
        saw_close_4002,
        "real workerd MatchRoom DO must close superseded connection with code 4002"
    );

    let _ = ws_a2.close(None).await;
    let _ = ws_b.close(None).await;
    drop(_wrangler);
    let _ = std::fs::remove_dir_all(&base);
}
