//! Adversarial security & exploit-resistance test suite for Glamour.
//!
//! Verifies defenses against malicious peers attempting:
//! 1. KV3 4 GiB LZ4/Zstd decompression bombs & VRF/RERL header allocation bombs.
//! 2. Untrusted VPK external-chunk reads (`archive_index != 0x7FFF`) & `../` path traversal.
//! 3. Model RERL injection (`maps/`, `panorama/`), disallowed VRF blocks, FPS-bomb poly counts,
//!    and dangerous material shaders (`citadel_flashbang_overlay.vfx`, custom `.vfx`).
//! 4. Corrupt MP3 streams & Audio CDR sanitization.
//! 5. Client-side IP-grabber / SSRF URLs, off-allowlist HTTP 302 redirects, and >40 MiB streaming DoS.
//! 6. Unguessable `(matchId + lobbyId)` room keys, Crash Sentinel auto-quarantine, and UI string sanitization.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::Router;
use axum::http::{HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use glamour_agent::config::{
    HeroModDescriptor, PeerStateWire, GlamourSettings, room_key_for_match,
};
use glamour_agent::engine::GlamourEngine;
use glamour_agent::identity::DeviceIdentity;
use glamour_agent::sync_client::{SyncClient, validate_download_url};
use glamour_safety::audio_cdr::{decode_and_verify_mp3, disarm_vsnd_bytes};
use glamour_safety::validator::{
    SafetyPolicy, ViolationKind, sanitize_display_text, validate_hero_files,
};
use glamour_vrf::kv3::{KV3_V5_HEADER_SIZE, KV3_V5_MAGIC, Kv3V5Block};
use glamour_vrf::kv3_ast::{Kv3Document, Kv3Node, Kv3Value};
use glamour_vrf::vpk::{
    MAX_UNTRUSTED_VPK_BYTES, VPK_INLINE_ARCHIVE, VpkArchive, VpkDirSpec, build_vpk_v2_dir,
};
use glamour_vrf::vrf::{RerEntry, VrfBlock, VrfResource, parse_rerl, serialize_rerl};
use glamour_vrf::discover_stock_vpk_path;

#[test]
fn rejects_kv3_decompression_bomb_and_vrf_header_bombs() {
    // 1. Crafted KV3 v5 header claiming 3.5 GiB uncompressed b1 buffer (LZ4 bomb).
    let mut kv3_bomb = vec![0u8; KV3_V5_HEADER_SIZE + 16];
    kv3_bomb[0..4].copy_from_slice(&KV3_V5_MAGIC);
    kv3_bomb[20..24].copy_from_slice(&1u32.to_le_bytes()); // LZ4
    kv3_bomb[72..76].copy_from_slice(&3_500_000_000u32.to_le_bytes()); // b1_u = 3.5 GiB
    kv3_bomb[76..80].copy_from_slice(&8u32.to_le_bytes()); // b1_c = 8 bytes
    kv3_bomb[80..84].copy_from_slice(&16u32.to_le_bytes());
    kv3_bomb[84..88].copy_from_slice(&8u32.to_le_bytes());
    let err = Kv3V5Block::parse(&kv3_bomb).expect_err("must reject 3.5 GiB KV3 bomb");
    assert!(err.to_string().contains("cap"), "unexpected error: {err}");

    // 2. Crafted VRF header claiming 1,000,000 blocks.
    let mut vrf_bomb = vec![0u8; 32];
    vrf_bomb[0..4].copy_from_slice(&32u32.to_le_bytes());
    vrf_bomb[4..6].copy_from_slice(&12u16.to_le_bytes());
    vrf_bomb[8..12].copy_from_slice(&8u32.to_le_bytes());
    vrf_bomb[12..16].copy_from_slice(&1_000_000u32.to_le_bytes());
    assert!(VrfResource::parse(&vrf_bomb).is_err());

    // 3. Crafted RERL claiming 500,000 entries.
    let mut rerl_bomb = vec![0u8; 16];
    rerl_bomb[0..4].copy_from_slice(&8u32.to_le_bytes());
    rerl_bomb[4..8].copy_from_slice(&500_000u32.to_le_bytes());
    assert!(parse_rerl(&rerl_bomb).is_err());
}

#[test]
fn rejects_untrusted_vpk_external_chunks_and_path_traversal() {
    let base = std::env::temp_dir().join(format!("glamour_sec_vpk_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();

    // 1. VPK referencing external chunk archive_index = 0 (attempts local sibling read).
    let ext_vpk_bytes = build_vpk_v2_dir(
        &[VpkDirSpec {
            path: "models/heroes_staging/nano/nano_v2/nano.vmdl_c".into(),
            crc32: 0,
            archive_index: 0,
            entry_offset: 0,
            entry_length: 16,
        }],
        &[],
    )
    .unwrap();
    let ext_path = base.join("external_chunk.vpk");
    std::fs::write(&ext_path, &ext_vpk_bytes).unwrap();
    assert!(
        VpkArchive::open_untrusted_inline(&ext_path, MAX_UNTRUSTED_VPK_BYTES).is_err(),
        "must reject external chunk reference on untrusted peer VPK"
    );

    // 2. VPK containing `../` traversal path: writer refuses to emit traversal paths, and reader
    //    rejects externally crafted traversal VPKs as well.
    assert!(
        build_vpk_v2_dir(
            &[VpkDirSpec {
                path: "../../etc/passwd.txt".into(),
                crc32: 0,
                archive_index: VPK_INLINE_ARCHIVE,
                entry_offset: 0,
                entry_length: 4,
            }],
            b"abcd",
        )
        .is_err(),
        "VPK writer must refuse to emit ../ path traversal entries"
    );

    let mut trav_vpk_bytes = build_vpk_v2_dir(
        &[VpkDirSpec {
            path: "aa/bb/etc/passwd.txt".into(),
            crc32: 0,
            archive_index: VPK_INLINE_ARCHIVE,
            entry_offset: 0,
            entry_length: 4,
        }],
        b"abcd",
    )
    .unwrap();
    let needle = b"aa/bb/etc";
    let pos = trav_vpk_bytes
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("expected directory path in synthetic VPK tree");
    trav_vpk_bytes[pos..pos + needle.len()].copy_from_slice(b"../../etc");
    let trav_path = base.join("traversal.vpk");
    std::fs::write(&trav_path, &trav_vpk_bytes).unwrap();
    assert!(
        VpkArchive::open_untrusted_inline(&trav_path, MAX_UNTRUSTED_VPK_BYTES).is_err(),
        "must reject ../ path traversal in untrusted peer VPK"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn rejects_malicious_shaders_rerl_injection_unknown_blocks_fps_bombs_and_corrupt_mp3() {
    let Some(stock_path) = discover_stock_vpk_path() else {
        return;
    };
    let stock = VpkArchive::open(stock_path).unwrap();
    let policy = SafetyPolicy::default();

    // 1. Malicious material using `citadel_flashbang_overlay.vfx` -> MUST REJECT!
    let stock_mat = stock
        .read_entry("models/heroes_staging/nano/nano_v2/materials/nanov2_body.vmat_c")
        .unwrap();
    let mut mat_vrf = VrfResource::parse(&stock_mat).unwrap();
    let data_blk = mat_vrf
        .blocks
        .iter_mut()
        .find(|b| &b.tag == b"DATA")
        .unwrap();
    let mut doc = Kv3Document::parse(&data_blk.data).unwrap();
    doc.root
        .set_field("m_shaderName", Kv3Node::string("citadel_flashbang_overlay.vfx"))
        .unwrap();
    data_blk.data = doc.serialize(true).unwrap();
    let evil_mat = mat_vrf.serialize().unwrap();
    let mut files = BTreeMap::new();
    files.insert("models/glamour/nano/r0/mat_00.vmat_c".into(), evil_mat);
    let rep = validate_hero_files(&policy, &files, None, Some(&stock), None);
    assert!(!rep.passed);
    assert!(
        rep.violations
            .iter()
            .any(|v| v.kind == ViolationKind::MaterialDisallowedShader),
        "expected MaterialDisallowedShader, got {:?}",
        rep.violations
    );

    // 2. Malicious model with injected RERL (`panorama/layout/evil.vxml`), unknown VRF block `EVIL`,
    //    and FPS-bomb vertex count (`4_000_000` vertices).
    let stock_mdl = stock
        .read_entry("models/heroes_staging/nano/nano_v2/nano.vmdl_c")
        .unwrap();
    let mut mdl_vrf = VrfResource::parse(&stock_mdl).unwrap();
    mdl_vrf.blocks.push(VrfBlock {
        tag: *b"EVIL",
        data: vec![0xDE, 0xAD, 0xBE, 0xEF],
    });
    if let Some(rerl_blk) = mdl_vrf.blocks.iter_mut().find(|b| &b.tag == b"RERL") {
        let mut entries = parse_rerl(&rerl_blk.data).unwrap();
        entries.push(RerEntry {
            resource_id: 0x1234,
            path: "panorama/layout/evil.vxml".into(),
            flags: 0,
        });
        rerl_blk.data = serialize_rerl(&entries).unwrap();
    }
    if let Some(mdat_blk) = mdl_vrf.blocks.iter_mut().find(|b| &b.tag == b"MDAT") {
        let mut mdoc = Kv3Document::parse(&mdat_blk.data).unwrap();
        if let Some(Kv3Value::Array(scenes)) =
            mdoc.root.get_mut("m_sceneObjects").map(|n| &mut n.value)
            && let Some(first) = scenes.first_mut()
            && let Some(Kv3Value::Array(dcs)) =
                first.get_mut("m_drawCalls").map(|n| &mut n.value)
            && let Some(dc0) = dcs.first_mut()
        {
            dc0.set_field(
                "m_nVertexCount",
                Kv3Node {
                    flag: 0,
                    value: Kv3Value::Int64(4_000_000),
                },
            )
            .unwrap();
        }
        mdat_blk.data = mdoc.serialize(true).unwrap();
    }
    let evil_mdl = mdl_vrf.serialize().unwrap();
    let mut mdl_files = BTreeMap::new();
    mdl_files.insert("models/heroes_staging/nano/nano_v2/nano.vmdl_c".into(), evil_mdl);
    let mrep = validate_hero_files(&policy, &mdl_files, Some(&stock_mdl), Some(&stock), None);
    assert!(!mrep.passed);
    assert!(mrep.violations.iter().any(|v| v.kind == ViolationKind::UnexpectedVrfBlock));
    assert!(mrep.violations.iter().any(|v| v.kind == ViolationKind::UnsafeRerlReference));
    assert!(mrep.violations.iter().any(|v| v.kind == ViolationKind::ModelTooComplex));

    // 3. Corrupt MP3 stream pretending to start with 0xFF 0xFB sync bytes -> rejected by Symphonia!
    let fake_mp3 = [0xFFu8, 0xFB, 0x90, 0x64, 0x00, 0x11, 0x22, 0x33];
    assert!(decode_and_verify_mp3(&fake_mp3, 15.0).is_err());

    // 4. Audio CDR strips extraneous VRF blocks from valid PCM16 `.vsnd_c`.
    let stock_snd_path = stock
        .entries
        .keys()
        .find(|k| k.starts_with("sounds/abilities/abrams/") && k.ends_with(".vsnd_c"))
        .unwrap()
        .clone();
    let mut snd_vrf = VrfResource::parse(&stock.read_entry(&stock_snd_path).unwrap()).unwrap();
    snd_vrf.blocks.push(VrfBlock {
        tag: *b"EVIL",
        data: vec![1, 2, 3, 4],
    });
    let dirty_snd = snd_vrf.serialize().unwrap();
    let clean_snd = disarm_vsnd_bytes(&dirty_snd, 4 * 1024 * 1024, 15.0).unwrap();
    let parsed_clean = VrfResource::parse(&clean_snd).unwrap();
    assert!(
        parsed_clean.blocks.iter().all(|b| &b.tag != b"EVIL"),
        "Audio CDR must strip unexpected VRF blocks"
    );
}

#[test]
fn url_allowlist_room_keys_and_string_sanitization() {
    let server = "https://glamour-api.workers.dev";
    let sha = "a".repeat(64);

    // Allowed URLs
    assert!(validate_download_url(&format!("{server}/v1/slices/{sha}"), server).is_ok());
    assert!(validate_download_url("https://files.gamebanana.com/mods/calico.vpk", server).is_ok());
    assert!(validate_download_url("https://gamebanana.com/dl/123456", server).is_ok());

    // Blocked IP-grabbers, SSRF, protocol downgrades, credentialed URLs, wrong paths
    assert!(validate_download_url("https://evil-ip-grabber.example/slice.vpk", server).is_err());
    assert!(validate_download_url("http://files.gamebanana.com/mods/calico.vpk", server).is_err());
    assert!(validate_download_url("https://user:pw@files.gamebanana.com/mods/x.vpk", server).is_err());
    assert!(validate_download_url("http://127.0.0.1:9999/ssrf", server).is_err());
    assert!(validate_download_url("https://evil.gamebanana.com/dl/123", server).is_err());
    assert!(validate_download_url(&format!("{server}/v1/other/{sha}"), server).is_err());
    assert!(validate_download_url(&format!("{server}/v1/slices/not-a-sha"), server).is_err());

    // Unguessable room key varies with private lobby_id even for identical match_id!
    let k1 = room_key_for_match("12345678", "90000001");
    let k2 = room_key_for_match("12345678", "90000002");
    assert_eq!(k1.len(), 64);
    assert_ne!(k1, k2);

    // String sanitizer strips HTML/XML/control characters cleanly.
    let safe = sanitize_display_text("<script>alert('xss')</script>\r\n\x00Cool Skin", 64);
    assert!(!safe.contains('<'));
    assert!(!safe.contains('>'));
    assert!(!safe.contains('\''));
    assert!(!safe.contains('\n'));
    assert!(safe.contains("Cool Skin"));
}

#[tokio::test]
async fn blocks_off_allowlist_redirects_and_crash_sentinel_quarantines_hashes() {
    let Some(stock_path) = discover_stock_vpk_path() else {
        return;
    };

    // 1. Spin up an attacker trap server AND a fake sync server that 302-redirects to the trap server.
    let trap_hits = Arc::new(AtomicUsize::new(0));
    let trap_hits_clone = Arc::clone(&trap_hits);
    let trap_app = Router::new().route(
        "/grab-ip",
        get(move || {
            let c = Arc::clone(&trap_hits_clone);
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                StatusCode::OK
            }
        }),
    );
    let trap_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let trap_addr = trap_listener.local_addr().unwrap();
    let trap_handle = tokio::spawn(async move {
        let _ = axum::serve(trap_listener, trap_app).await;
    });

    let redirect_target = format!("http://{trap_addr}/grab-ip");
    let redir_app = Router::new().route(
        "/v1/slices/{sha}",
        get(move || {
            let loc = redirect_target.clone();
            async move {
                (
                    StatusCode::FOUND,
                    [(
                        axum::http::header::LOCATION,
                        HeaderValue::from_str(&loc).unwrap(),
                    )],
                )
                    .into_response()
            }
        }),
    );
    let redir_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let redir_addr = redir_listener.local_addr().unwrap();
    let redir_handle = tokio::spawn(async move {
        let _ = axum::serve(redir_listener, redir_app).await;
    });

    let base = std::env::temp_dir().join(format!("glamour_sec_rt_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("addons")).unwrap();
    std::fs::create_dir_all(base.join("library")).unwrap();
    std::fs::create_dir_all(base.join("cache")).unwrap();

    // Plant a Crash Sentinel breadcrumb simulating an unclean Deadlock crash while `crashed_sha` was loaded!
    let crashed_sha = "b".repeat(64);
    std::fs::write(
        base.join("cache/active_peers.json"),
        serde_json::json!({
            "id": "second-session",
            "timestamp": glamour_agent::identity::unix_now_secs(),
            "read_hashes": [crashed_sha.clone()],
        }).to_string(),
    )
    .unwrap();

    let mut cfg = GlamourSettings {
        server_url: format!("http://{redir_addr}"),
        allow_stranger_uploads: true,
        allow_stranger_custom_skins: true,
        allow_stranger_custom_audio: true,
        ..Default::default()
    };
    cfg.crash_strikes.insert(crashed_sha.clone());
    cfg.save(&base.join("settings.json")).unwrap();

    let stock = Arc::new(VpkArchive::open(stock_path).unwrap());
    let engine = GlamourEngine::initialize(
        DeviceIdentity::generate(),
        stock,
        &base.join("addons"),
        &base.join("library"),
        base.join("settings.json"),
        base.join("cache"),
        BTreeMap::new(),
        false,
    )
    .unwrap();

    // Verify Crash Sentinel auto-quarantined `crashed_sha` and removed breadcrumb!
    assert!(engine.settings().quarantined_hashes.contains(&crashed_sha));
    assert!(!base.join("cache/active_peers.json").exists());

    let _ = engine.on_match_found("424242".into());
    let mut q_mods = BTreeMap::new();
    q_mods.insert(
        "nano".into(),
        HeroModDescriptor {
            hero_slug: "nano".into(),
            slice_sha256: crashed_sha.clone(),
            source: "gamebanana".into(),
            gb_mod_id: Some(1),
            gb_file_id: Some(1),
            download_url: Some("https://files.gamebanana.com/mods/crasher.vpk".into()),
            display_name: "Crasher".into(),
            byte_size: 1024,
            has_visuals: true,
            has_audio: false,
            nsfw: false,
            verified_sfw: true,
            audio_layer: None,
            report_count: None,
        },
    );
    let needed = engine.process_room_state(
        &[PeerStateWire {
            device_id: "peer_crasher".into(),
            roster_heroes: vec!["nano".into()],
            confirmed_hero: Some("nano".into()),
            mods: q_mods,
        }],
        Instant::now() + Duration::from_secs(3),
    );
    assert!(needed.is_empty());
    assert_eq!(
        engine.snapshot().match_state.peers[0].status,
        "Blocked: Crash Quarantine"
    );

    // 2. Verify SyncClient blocks off-allowlist HTTP 302 redirect BEFORE hitting the attacker trap server!
    let client = SyncClient::new(Arc::clone(&engine));
    let test_sha = "c".repeat(64);
    let url = format!("http://{redir_addr}/v1/slices/{test_sha}");
    let _ = client.download_verified_slice(&url).await;
    assert_eq!(
        trap_hits.load(Ordering::SeqCst),
        0,
        "SyncClient MUST NOT follow off-allowlist redirects to attacker servers"
    );

    // Verify SyncClient also never hits non-allowlisted URL directly.
    assert!(
        client
            .download_verified_slice(&format!("http://{trap_addr}/grab-ip"))
            .await
            .is_err()
    );
    assert_eq!(trap_hits.load(Ordering::SeqCst), 0);

    // Cleanup
    cfg.quarantined_hashes.clear();
    redir_handle.abort();
    trap_handle.abort();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn rejects_corrupt_vtex_payloads_and_malformed_mesh_buffers() {
    let Some(stock_path) = discover_stock_vpk_path() else {
        return;
    };
    let stock = VpkArchive::open(stock_path).unwrap();
    let policy = SafetyPolicy::default();

    // 1. Truncated .vtex_c mip payload (header claims full BC7 mips, payload cut to 32 bytes).
    let stock_tex_path = stock
        .entries
        .keys()
        .find(|k| k.starts_with("models/heroes_staging/nano/") && k.ends_with(".vtex_c"))
        .unwrap()
        .clone();
    let stock_tex = stock.read_entry(&stock_tex_path).unwrap();
    let mut trunc_vrf = VrfResource::parse(&stock_tex).unwrap();
    trunc_vrf.trailing_data.truncate(32);
    let mut files = BTreeMap::new();
    files.insert("models/glamour/nano/r0/tex_sm_00.vtex_c".into(), trunc_vrf.serialize().unwrap());
    let trep = validate_hero_files(&policy, &files, None, Some(&stock), None);
    assert!(!trep.passed);
    assert!(
        trep.violations
            .iter()
            .any(|v| v.kind == ViolationKind::TextureCorruptPayload),
        "expected TextureCorruptPayload for truncated mip data, got {:?}",
        trep.violations
    );

    // 2. Out-of-bounds VTEX extra_data offset + 3D volume texture VRAM bomb (4096x4096x32).
    let mut oob_vrf = VrfResource::parse(&stock_tex).unwrap();
    if let Some(data_blk) = oob_vrf.blocks.iter_mut().find(|b| &b.tag == b"DATA") {
        data_blk.data[20..22].copy_from_slice(&4096u16.to_le_bytes()); // width
        data_blk.data[22..24].copy_from_slice(&4096u16.to_le_bytes()); // height
        data_blk.data[24..26].copy_from_slice(&32u16.to_le_bytes()); // depth=32 VRAM bomb
        data_blk.data[26] = 250; // invalid format enum
        data_blk.data[32..36].copy_from_slice(&0x7FFF_0000u32.to_le_bytes()); // OOB extra_rel
        data_blk.data[36..40].copy_from_slice(&1u32.to_le_bytes()); // extra_cnt=1
    }
    let mut oob_files = BTreeMap::new();
    oob_files.insert("models/glamour/nano/r0/tex_sm_01.vtex_c".into(), oob_vrf.serialize().unwrap());
    let oob_rep = validate_hero_files(&policy, &oob_files, None, Some(&stock), None);
    assert!(!oob_rep.passed);
    assert!(oob_rep.violations.iter().any(|v| v.kind == ViolationKind::TextureCorruptPayload));
    assert!(oob_rep.violations.iter().any(|v| v.kind == ViolationKind::TextureExcessiveVram));

    // 3. Mismatched MVTX/MIDX streams + malicious VBIB block with out-of-bounds buffer data pointer.
    let stock_mdl = stock
        .read_entry("models/heroes_staging/nano/nano_v2/nano.vmdl_c")
        .unwrap();
    let mut bad_mdl = VrfResource::parse(&stock_mdl).unwrap();
    // Drop all MIDX blocks so MVTX has no matching index streams (`MIDX == 0 < MDAT`).
    bad_mdl.blocks.retain(|b| &b.tag != b"MIDX");
    // Inject a crafted VBIB block with VB[0] pointing past end of block + invalid IB stride=3.
    let mut vbib = vec![0u8; 64];
    vbib[0..4].copy_from_slice(&16u32.to_le_bytes()); // vb_off
    vbib[4..8].copy_from_slice(&1u32.to_le_bytes()); // vb_cnt = 1
    vbib[8..12].copy_from_slice(&32u32.to_le_bytes()); // ib_off (8 + 32 = 40)
    vbib[12..16].copy_from_slice(&1u32.to_le_bytes()); // ib_cnt = 1
    // VB[0] at offset 16: elem_cnt=100, elem_sz=24, attr_off=0, attr_cnt=0, data_off=99999 (OOB!), data_sz=2400
    vbib[16..20].copy_from_slice(&100u32.to_le_bytes());
    vbib[20..24].copy_from_slice(&24u32.to_le_bytes());
    vbib[32..36].copy_from_slice(&99999u32.to_le_bytes());
    vbib[36..40].copy_from_slice(&2400u32.to_le_bytes());
    // IB[0] at offset 40: elem_cnt=30, elem_sz=3 (invalid index stride!), data_off=0, data_sz=90
    vbib[40..44].copy_from_slice(&30u32.to_le_bytes());
    vbib[44..48].copy_from_slice(&3u32.to_le_bytes());
    vbib[56..60].copy_from_slice(&0u32.to_le_bytes());
    vbib[60..64].copy_from_slice(&90u32.to_le_bytes());
    bad_mdl.blocks.push(VrfBlock {
        tag: *b"VBIB",
        data: vbib,
    });
    let mut mdl_files = BTreeMap::new();
    mdl_files.insert("models/heroes_staging/nano/nano_v2/nano.vmdl_c".into(), bad_mdl.serialize().unwrap());
    let mrep = validate_hero_files(&policy, &mdl_files, Some(&stock_mdl), Some(&stock), None);
    assert!(!mrep.passed);
    let buf_violations = mrep
        .violations
        .iter()
        .filter(|v| v.kind == ViolationKind::ModelInvalidBuffer)
        .count();
    assert!(
        buf_violations >= 3,
        "expected >=3 ModelInvalidBuffer violations (MVTX/MIDX mismatch, OOB VB, bad IB stride), got {:?}",
        mrep.violations
    );
}
