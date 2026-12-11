//! Integration and adversarial security tests for GameBanana peer mod downloads,
//! safe ZIP archive unpacking, allowlisted redirects, hero slicing, and R2 fallback.

use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::Path as AxumPath;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use glamour_agent::config::{HeroModDescriptor, PeerStateWire, GlamourSettings};
use glamour_agent::engine::GlamourEngine;
use glamour_agent::identity::{DeviceIdentity, sha256_hex};
use glamour_agent::sync_client::gb_archive::{
    ArchiveError, ArchiveLimits, HashMatchKind, MAX_ZIP_ENTRIES, PayloadFormat, RAR_MAGIC,
    SEVEN_ZIP_MAGIC, detect_payload_format, extract_hero_slice_from_payload,
    inspect_zip_vpk_entries, slice_vpk_bytes_for_hero, validate_zip_entry_path,
};
use glamour_agent::sync_client::{
    PeerDownloadError, PeerFetchSource, SyncClient, validate_download_url,
};
use glamour_vrf::hero_catalog::HeroCatalog;
use glamour_vrf::vpk::{VPK_INLINE_ARCHIVE, VpkArchive, VpkDirSpec, build_vpk_v2_dir, crc32};
use glamour_vrf::{discover_stock_vpk_path, env_test_vpk_path};
use zip::CompressionMethod;
use zip::write::SimpleFileOptions;

fn build_zip_bytes(entries: &[(&str, &[u8], CompressionMethod, Option<u32>)]) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut cursor);
        for (name, data, method, unix_mode) in entries {
            let mut opts = SimpleFileOptions::default().compression_method(*method);
            if let Some(mode) = unix_mode {
                opts = opts.unix_permissions(*mode);
            }
            writer.start_file(*name, opts).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }
    cursor.into_inner()
}

fn overwrite_zip_declared_uncompressed_size(zip_bytes: &mut [u8], real_size: u32, fake_size: u32) {
    let real_le = real_size.to_le_bytes();
    let fake_le = fake_size.to_le_bytes();

    // Local file header (`PK\x03\x04`): uncompressed size lives at offset +22..+26.
    assert!(zip_bytes.starts_with(&[0x50, 0x4B, 0x03, 0x04]));
    assert_eq!(&zip_bytes[22..26], &real_le);
    zip_bytes[22..26].copy_from_slice(&fake_le);

    // Central directory header (`PK\x01\x02`): uncompressed size lives at offset +24..+28.
    let cd_pos = zip_bytes
        .windows(4)
        .position(|w| w == [0x50, 0x4B, 0x01, 0x02])
        .expect("central directory header");
    assert_eq!(&zip_bytes[cd_pos + 24..cd_pos + 28], &real_le);
    zip_bytes[cd_pos + 24..cd_pos + 28].copy_from_slice(&fake_le);
}

fn register_peer_in_engine(engine: &GlamourEngine, hero_slug: &str, desc: &HeroModDescriptor) {
    let _ = engine.on_match_found("900100".into());
    let mut mods = BTreeMap::new();
    mods.insert(hero_slug.to_string(), desc.clone());
    let needed = engine.process_room_state(
        &[PeerStateWire {
            device_id: "peer_gb_tester".into(),
            roster_heroes: vec![hero_slug.to_string()],
            confirmed_hero: Some(hero_slug.to_string()),
            mods,
        }],
        Instant::now() + Duration::from_secs(5),
    );
    assert_eq!(
        needed.len(),
        1,
        "peer mod must be accepted for download by process_room_state"
    );
}

fn build_test_engine(
    tag: &str,
    server_url: &str,
    stock: Arc<VpkArchive>,
) -> (std::path::PathBuf, Arc<GlamourEngine>) {
    static DIR_SEQ: AtomicUsize = AtomicUsize::new(1);
    let seq = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let base = std::env::temp_dir().join(format!(
        "glamour_gb_test_{tag}_{}_{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("addons")).unwrap();
    std::fs::create_dir_all(base.join("library")).unwrap();
    std::fs::create_dir_all(base.join("cache")).unwrap();

    let cfg = GlamourSettings {
        server_url: server_url.to_string(),
        allow_stranger_uploads: true,
        allow_stranger_custom_skins: true,
        allow_stranger_custom_audio: true,
        ..Default::default()
    };
    cfg.save(&base.join("settings.json")).unwrap();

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
    (base, engine)
}

#[test]
fn payload_magic_detection_and_strict_url_allowlist() {
    assert_eq!(
        detect_payload_format(&[0x34, 0x12, 0xAA, 0x55, 0x02, 0x00]),
        PayloadFormat::Vpk
    );
    assert_eq!(
        detect_payload_format(&[0x50, 0x4B, 0x03, 0x04, 0x14, 0x00]),
        PayloadFormat::Zip
    );
    assert_eq!(
        detect_payload_format(&SEVEN_ZIP_MAGIC),
        PayloadFormat::SevenZip
    );
    assert_eq!(detect_payload_format(&RAR_MAGIC), PayloadFormat::Rar);
    assert_eq!(
        detect_payload_format(b"<!DOCTYPE html><html>404</html>"),
        PayloadFormat::Unknown
    );

    let server = "https://glamour-api.workers.dev";
    let sha = "a".repeat(64);

    // Allowed URLs
    assert!(validate_download_url(&format!("{server}/v1/slices/{sha}"), server).is_ok());
    assert!(validate_download_url("https://files.gamebanana.com/mods/calico.zip", server).is_ok());
    assert!(validate_download_url("https://gamebanana.com/dl/123456", server).is_ok());
    assert!(validate_download_url("https://gamebanana.com/dl/123456/", server).is_ok());

    // Blocked URLs: bad GB paths, non-HTTPS, non-443, subdomains, LAN SSRF, credentials, query strings
    assert!(validate_download_url("https://gamebanana.com/dl/", server).is_err());
    assert!(validate_download_url("https://gamebanana.com/dl/not-numeric", server).is_err());
    assert!(validate_download_url("https://gamebanana.com/mods/123456", server).is_err());
    assert!(validate_download_url("https://files.gamebanana.com/", server).is_err());
    assert!(validate_download_url("http://files.gamebanana.com/mods/calico.zip", server).is_err());
    assert!(
        validate_download_url("https://files.gamebanana.com:8443/mods/calico.zip", server).is_err()
    );
    assert!(
        validate_download_url("https://evil.gamebanana.com/mods/calico.zip", server).is_err()
    );
    assert!(validate_download_url("https://attacker.example/mods/calico.zip", server).is_err());
    assert!(validate_download_url("http://169.254.169.254/latest/meta-data", server).is_err());
    assert!(validate_download_url("http://127.0.0.1:8080/v1/slices/abc", server).is_err());
    assert!(
        validate_download_url("https://user:pass@files.gamebanana.com/mods/a.zip", server).is_err()
    );
    assert!(
        validate_download_url(&format!("{server}/v1/slices/{sha}?extra=1"), server).is_err()
    );
}

#[test]
fn malicious_zip_rejection_paths_executables_bombs_and_unsupported_formats() {
    let limits = ArchiveLimits::default();

    // 1. Direct path validator checks (including NUL, backslash root-escape, Windows drive, traversal)
    assert_eq!(
        validate_zip_entry_path(r"MyMod\addons\pak01_dir.vpk").unwrap(),
        "MyMod/addons/pak01_dir.vpk"
    );
    for bad_path in [
        "../../evil.vpk",
        "addons/../../evil.vpk",
        r"..\..\evil.vpk",
        r"\evil.vpk",
        "/etc/passwd.vpk",
        r"C:\Windows\evil.vpk",
        "mods/evil\0.vpk",
        "mods/file.vpk:stream.exe",
    ] {
        let Err(err) = validate_zip_entry_path(bad_path) else {
            panic!("must reject unsafe path '{bad_path}'");
        };
        assert!(
            matches!(err, ArchiveError::UnsafePath { .. }),
            "expected UnsafePath for '{bad_path}', got {err:?}"
        );
        assert!(err.is_hard_security_rejection());
    }

    // 2. ZIP containing path traversal (`../../evil.vpk`) -> rejected before decompression!
    let trav_zip = build_zip_bytes(&[("../../evil.vpk", b"not-even-read", CompressionMethod::Stored, None)]);
    let trav_err = inspect_zip_vpk_entries(&trav_zip, &limits).unwrap_err();
    assert!(
        matches!(trav_err, ArchiveError::UnsafePath { .. }),
        "expected UnsafePath, got {trav_err:?}"
    );
    assert!(trav_err.is_hard_security_rejection());

    // 3. ZIP containing executable payloads alongside a harmless VPK -> MUST REJECT!
    for evil_file in [
        "payload.exe",
        "tools/helper.dll",
        "scripts/install.bat",
        "run.cmd",
        "setup.ps1",
        "run.sh",
        "macro.vbs",
        "saver.scr",
        "setup.msi",
        "libevil.so",
        "libevil.so.1",
        "libevil.dylib",
        "payload.exe.",
    ] {
        let evil_zip = build_zip_bytes(&[
            ("addons/pak01_dir.vpk", b"dummy", CompressionMethod::Stored, None),
            (evil_file, b"MZ-payload", CompressionMethod::Stored, None),
        ]);
        let Err(err) = inspect_zip_vpk_entries(&evil_zip, &limits) else {
            panic!("must reject ZIP containing '{evil_file}'");
        };
        assert!(
            matches!(err, ArchiveError::DisallowedExecutable { .. }),
            "expected DisallowedExecutable for '{evil_file}', got {err:?}"
        );
        assert!(err.is_hard_security_rejection());
    }

    // 4. ZIP containing a Unix symlink entry -> MUST REJECT!
    let mut sym_cursor = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut sym_cursor);
        writer
            .add_symlink(
                "addons/link.vpk",
                "/etc/passwd",
                SimpleFileOptions::default(),
            )
            .unwrap();
        writer.finish().unwrap();
    }
    let sym_zip = sym_cursor.into_inner();
    let sym_err = inspect_zip_vpk_entries(&sym_zip, &limits).unwrap_err();
    assert!(matches!(sym_err, ArchiveError::DisallowedSymlink { .. }));
    assert!(sym_err.is_hard_security_rejection());

    // 5. ZIP exceeding max entry count (129 > 128) -> rejected as benign structural cap
    //    (eligible for R2 fallback when policy permits, NOT a hard security rejection; AGT-M4).
    let names: Vec<String> = (0..=MAX_ZIP_ENTRIES)
        .map(|i| format!("junk/file_{i:03}.txt"))
        .collect();
    let entries: Vec<(&str, &[u8], CompressionMethod, Option<u32>)> = names
        .iter()
        .map(|n| (n.as_str(), b"x".as_slice(), CompressionMethod::Stored, None))
        .collect();
    let flood_zip = build_zip_bytes(&entries);
    let flood_err = inspect_zip_vpk_entries(&flood_zip, &limits).unwrap_err();
    assert!(matches!(flood_err, ArchiveError::TooManyEntries { .. }));
    assert!(!flood_err.is_hard_security_rejection());
    assert!(flood_err.is_r2_fallback_eligible());

    // 6. Zip-bomb #1: honest header exceeding uncompressed cap (custom 2 MiB cap, 3 MiB zeros).
    let bomb_data = vec![0u8; 3 * 1024 * 1024];
    let honest_bomb_zip = build_zip_bytes(&[(
        "bomb.vpk",
        &bomb_data,
        CompressionMethod::Deflated,
        None,
    )]);
    let tight_limits = ArchiveLimits {
        max_uncompressed_bytes: 2 * 1024 * 1024,
        ..Default::default()
    };
    let honest_err = inspect_zip_vpk_entries(&honest_bomb_zip, &tight_limits).unwrap_err();
    assert!(
        matches!(honest_err, ArchiveError::UncompressedSizeExceeded { .. }),
        "expected UncompressedSizeExceeded, got {honest_err:?}"
    );
    assert!(honest_err.is_hard_security_rejection());

    // 7. Zip-bomb #2: FORGED ZIP header claiming only 1024 bytes uncompressed while DEFLATE
    //    actually inflates to 3 MiB (~1000:1 ratio) -> MUST reject via streaming ratio / take guard!
    let mut forged_bomb_zip = honest_bomb_zip.clone();
    overwrite_zip_declared_uncompressed_size(&mut forged_bomb_zip, bomb_data.len() as u32, 1024);

    // Against default 64 MiB limits, the >100:1 compression ratio guard catches it at ~1 MiB!
    let ratio_err = inspect_zip_vpk_entries(&forged_bomb_zip, &limits).unwrap_err();
    assert!(
        matches!(ratio_err, ArchiveError::ZipBomb { .. }),
        "forged-header bomb must trip ZipBomb ratio guard, got {ratio_err:?}"
    );
    assert!(ratio_err.is_hard_security_rejection());

    // Against a smaller 512 KiB uncompressed cap (below 1 MiB ratio threshold), the strict
    // `take(remaining + 1)` cap catches the forged header cleanly!
    let small_cap_limits = ArchiveLimits {
        max_uncompressed_bytes: 512 * 1024,
        ..Default::default()
    };
    let take_err = inspect_zip_vpk_entries(&forged_bomb_zip, &small_cap_limits).unwrap_err();
    assert!(
        matches!(take_err, ArchiveError::UncompressedSizeExceeded { .. }),
        "forged-header bomb must trip streaming take(limit+1) cap, got {take_err:?}"
    );

    // 8. `.7z` and `.rar` magic rejection -> typed UnsupportedArchiveFormat (R2 fallback eligible!)
    let empty_catalog = HeroCatalog {
        heroes: BTreeMap::new(),
        by_id: HashMap::new(),
        asset_owners: HashMap::new(),
    };
    let mut fake_7z = SEVEN_ZIP_MAGIC.to_vec();
    fake_7z.extend_from_slice(&[0u8; 32]);
    let err_7z = extract_hero_slice_from_payload(&fake_7z, &empty_catalog, "nano", None, &limits)
        .unwrap_err();
    assert!(matches!(
        err_7z,
        ArchiveError::UnsupportedArchiveFormat { format: "7z" }
    ));
    assert!(err_7z.is_r2_fallback_eligible());

    let mut fake_rar = RAR_MAGIC.to_vec();
    fake_rar.extend_from_slice(&[0x1A, 0x07, 0x01, 0x00, 0x00, 0x00]);
    let err_rar =
        extract_hero_slice_from_payload(&fake_rar, &empty_catalog, "nano", None, &limits)
            .unwrap_err();
    assert!(matches!(
        err_rar,
        ArchiveError::UnsupportedArchiveFormat { format: "rar" }
    ));
    assert!(err_rar.is_r2_fallback_eligible());
}

#[test]
fn rejects_split_multichunk_vpk_in_zip_cleanly() {
    let Some(stock_path) = discover_stock_vpk_path() else {
        return;
    };
    let stock = VpkArchive::open(stock_path).unwrap();
    let catalog = HeroCatalog::from_stock_vpk(&stock).unwrap();

    // Build a split multi-chunk directory VPK (`archive_index = 0`) paired with a raw `pak01_000.vpk` chunk.
    let split_dir_vpk = build_vpk_v2_dir(
        &[VpkDirSpec {
            path: "models/heroes_staging/nano/nano_v2/nano.vmdl_c".into(),
            crc32: 0x1234_5678,
            archive_index: 0,
            entry_offset: 0,
            entry_length: 64,
        }],
        &[],
    )
    .unwrap();
    let split_zip = build_zip_bytes(&[
        ("MyMod/pak01_dir.vpk", &split_dir_vpk, CompressionMethod::Stored, None),
        ("MyMod/pak01_000.vpk", &[0xAAu8; 64], CompressionMethod::Stored, None),
    ]);

    let err = extract_hero_slice_from_payload(
        &split_zip,
        &catalog,
        "nano",
        None,
        &ArchiveLimits::default(),
    )
    .unwrap_err();
    assert!(
        matches!(err, ArchiveError::SplitMultiChunkVpk),
        "split multi-chunk VPK must return SplitMultiChunkVpk, got {err:?}"
    );
    assert!(err.is_r2_fallback_eligible());
}

#[tokio::test]
async fn e2e_direct_r2_slice_download_cache_and_corrupt_cache_recovery() {
    let (Some(stock_path), Some(calico_path)) = (
        discover_stock_vpk_path(),
        env_test_vpk_path("GLAMOUR_TEST_SKIN_VPK"),
    ) else {
        return;
    };
    let stock = Arc::new(VpkArchive::open(stock_path).unwrap());
    let sc_bytes = Arc::new(std::fs::read(calico_path).unwrap());
    let sc_sha = sha256_hex(&sc_bytes);
    let bad_sha = "f".repeat(64);

    let r2_hits = Arc::new(AtomicUsize::new(0));
    let r2_hits_srv = Arc::clone(&r2_hits);
    let sc_bytes_srv = Arc::clone(&sc_bytes);
    let sc_sha_srv = sc_sha.clone();
    let bad_sha_srv = bad_sha.clone();

    let app = Router::new().route(
        "/v1/slices/{sha}",
        get(move |AxumPath(sha): AxumPath<String>| {
            let hits = Arc::clone(&r2_hits_srv);
            let bytes = Arc::clone(&sc_bytes_srv);
            let good = sc_sha_srv.clone();
            let bad = bad_sha_srv.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                if sha == good {
                    (StatusCode::OK, (*bytes).clone()).into_response()
                } else if sha == bad {
                    // Valid VPK magic, wrong hash -> must be blocked as Hash Mismatch!
                    (StatusCode::OK, (*bytes).clone()).into_response()
                } else {
                    StatusCode::NOT_FOUND.into_response()
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let srv_url = format!("http://{addr}");

    let (base, engine) = build_test_engine("direct_r2", &srv_url, Arc::clone(&stock));
    let client = SyncClient::new(Arc::clone(&engine));

    let desc = HeroModDescriptor {
        hero_slug: "nano".into(),
        slice_sha256: sc_sha.clone(),
        source: "r2".into(),
        gb_mod_id: None,
        gb_file_id: None,
        download_url: Some(format!("/v1/slices/{sc_sha}")),
        display_name: "Swedish Calico".into(),
        byte_size: sc_bytes.len() as u64,
        has_visuals: true,
        has_audio: false,
        nsfw: false,
        verified_sfw: false,
        audio_layer: None,
        report_count: None,
    };

    // 1. Cold fetch downloads from R2, verifies SHA-256 + safety, and loads cleanly.
    register_peer_in_engine(&engine, "nano", &desc);
    let out = client
        .fetch_and_apply_peer_mod_result(&srv_url, "nano", &desc)
        .await
        .expect("direct R2 slice fetch should succeed");
    assert_eq!(out.source, PeerFetchSource::DirectR2);
    assert_eq!(out.applied_sha256, sc_sha);
    assert_eq!(r2_hits.load(Ordering::SeqCst), 1);
    assert_eq!(engine.snapshot().match_state.peers[0].status, "Loaded");

    // 2. Warm fetch hits verified local disk cache with zero network requests!
    register_peer_in_engine(&engine, "nano", &desc);
    let cached_out = client
        .fetch_and_apply_peer_mod_result(&srv_url, "nano", &desc)
        .await
        .expect("cached fetch should succeed");
    assert_eq!(cached_out.source, PeerFetchSource::LocalCache);
    assert_eq!(r2_hits.load(Ordering::SeqCst), 1);

    // 3. Corrupt disk cache file -> SyncClient detects bad hash, deletes it, and recovers from R2!
    let cached_path = engine.cached_blob_path(&sc_sha);
    std::fs::write(&cached_path, b"corrupted-disk-bytes").unwrap();
    register_peer_in_engine(&engine, "nano", &desc);
    let recovered = client
        .fetch_and_apply_peer_mod_result(&srv_url, "nano", &desc)
        .await
        .expect("corrupt cache must self-heal via R2 re-download");
    assert_eq!(recovered.source, PeerFetchSource::DirectR2);
    assert_eq!(r2_hits.load(Ordering::SeqCst), 2);
    assert_eq!(engine.snapshot().match_state.peers[0].status, "Loaded");

    // 4. Tampered bytes from R2 (hash mismatch) -> rejected cleanly!
    let mut bad_desc = desc.clone();
    bad_desc.slice_sha256 = bad_sha.clone();
    bad_desc.download_url = Some(format!("/v1/slices/{bad_sha}"));
    register_peer_in_engine(&engine, "nano", &bad_desc);
    let err = client
        .fetch_and_apply_peer_mod_result(&srv_url, "nano", &bad_desc)
        .await
        .unwrap_err();
    assert!(matches!(err, PeerDownloadError::HashMismatch));
    assert_eq!(
        engine.snapshot().match_state.peers[0].status,
        "Blocked: Hash Mismatch"
    );

    // 5. Path traversal inside `slice_sha256` -> rejected before touching cache or network!
    let hits_before = r2_hits.load(Ordering::SeqCst);
    let mut trav_desc = desc.clone();
    trav_desc.slice_sha256 = "../../etc/passwd".into();
    register_peer_in_engine(&engine, "nano", &trav_desc);
    let trav_err = client
        .fetch_and_apply_peer_mod_result(&srv_url, "nano", &trav_desc)
        .await
        .unwrap_err();
    assert!(matches!(trav_err, PeerDownloadError::InvalidHash(_)));
    assert_eq!(r2_hits.load(Ordering::SeqCst), hits_before);

    engine.clear_crash_sentinel();
    srv_handle.abort();
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn e2e_gamebanana_zip_allowlisted_redirect_multi_vpk_hero_slicing_and_derived_cache() {
    let (Some(stock_path), Some(calico_path)) = (
        discover_stock_vpk_path(),
        env_test_vpk_path("GLAMOUR_TEST_SKIN_VPK"),
    ) else {
        return;
    };
    let stock = Arc::new(VpkArchive::open(stock_path).unwrap());
    let catalog = HeroCatalog::from_stock_vpk(&stock).unwrap();
    let raw_sc_bytes = std::fs::read(&calico_path).unwrap();

    // Build a multi-content VPK containing ALL Swedish Calico files PLUS a global HUD file
    // (`panorama/layout/hud_extra.vxml_c`) to prove hero slicing strips non-hero/global files!
    let sc_vpk = VpkArchive::open(&calico_path).unwrap();
    let mut specs = Vec::new();
    let mut inline_data = Vec::new();
    for path in sc_vpk.entries.keys() {
        let bytes = sc_vpk.read_entry(path).unwrap();
        specs.push(VpkDirSpec {
            path: path.clone(),
            crc32: crc32(&bytes),
            archive_index: VPK_INLINE_ARCHIVE,
            entry_offset: inline_data.len() as u32,
            entry_length: bytes.len() as u32,
        });
        inline_data.extend_from_slice(&bytes);
    }
    let fake_hud = b"<!-- global HUD file that must be stripped by hero slicer -->";
    specs.push(VpkDirSpec {
        path: "panorama/layout/hud_extra.vxml_c".into(),
        crc32: crc32(fake_hud),
        archive_index: VPK_INLINE_ARCHIVE,
        entry_offset: inline_data.len() as u32,
        entry_length: fake_hud.len() as u32,
    });
    inline_data.extend_from_slice(fake_hud);
    let mixed_calico_vpk = build_vpk_v2_dir(&specs, &inline_data).unwrap();

    // Also build a decoy VPK belonging to a different hero (`atlas`) inside the same ZIP!
    let atlas_sound = stock
        .entries
        .keys()
        .find(|k| k.starts_with("sounds/abilities/abrams/") && k.ends_with(".vsnd_c"))
        .unwrap()
        .clone();
    let atlas_sound_bytes = stock.read_entry(&atlas_sound).unwrap();
    let decoy_atlas_vpk = build_vpk_v2_dir(
        &[VpkDirSpec {
            path: atlas_sound,
            crc32: crc32(&atlas_sound_bytes),
            archive_index: VPK_INLINE_ARCHIVE,
            entry_offset: 0,
            entry_length: atlas_sound_bytes.len() as u32,
        }],
        &atlas_sound_bytes,
    )
    .unwrap();

    // Compute expected deterministic hero-slice SHA-256 for Swedish Calico (`nano`).
    let expected_slice = slice_vpk_bytes_for_hero(
        &raw_sc_bytes,
        &catalog,
        "nano",
        &ArchiveLimits::default(),
    )
    .unwrap();
    let sliced_sha = expected_slice.sliced_sha256.clone();

    // Pack nested ZIP with README, preview, decoy `atlas` VPK, and nested `SwedishCalico/addons/pak01_dir.vpk`.
    let zip_bytes = Arc::new(build_zip_bytes(&[
        ("SwedishCalico/README.txt", b"Swedish Calico mod", CompressionMethod::Deflated, None),
        ("SwedishCalico/preview.png", b"\x89PNG\r\n\x1a\n", CompressionMethod::Stored, None),
        ("OtherHero/pak02_dir.vpk", &decoy_atlas_vpk, CompressionMethod::Stored, None),
        (
            "SwedishCalico/addons/pak01_dir.vpk",
            &mixed_calico_vpk,
            CompressionMethod::Stored,
            None,
        ),
    ]));
    let zip_sha = sha256_hex(&zip_bytes);

    // Confirm pure `extract_hero_slice_from_payload` selects `SwedishCalico/addons/pak01_dir.vpk`
    // and strips the global HUD file cleanly!
    let direct_check = extract_hero_slice_from_payload(
        &zip_bytes,
        &catalog,
        "nano",
        Some(&sliced_sha),
        &ArchiveLimits::default(),
    )
    .unwrap();
    assert_eq!(direct_check.hash_match, Some(HashMatchKind::FinalVpkBytes));
    assert_eq!(
        direct_check.selected_archive_entry.as_deref(),
        Some("SwedishCalico/addons/pak01_dir.vpk")
    );
    assert_eq!(direct_check.vpk_sha256, sliced_sha);

    // Spin up mock GameBanana CDN server + mock GameBanana `/dl/<id>` redirector + mock R2 server.
    let cdn_hits = Arc::new(AtomicUsize::new(0));
    let cdn_hits_srv = Arc::clone(&cdn_hits);
    let zip_for_cdn = Arc::clone(&zip_bytes);
    let cdn_app = Router::new().route(
        "/mods/swedish_calico.zip",
        get(move || {
            let hits = Arc::clone(&cdn_hits_srv);
            let body = Arc::clone(&zip_for_cdn);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (StatusCode::OK, (*body).clone()).into_response()
            }
        }),
    );
    let cdn_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let cdn_addr = cdn_listener.local_addr().unwrap();
    let cdn_handle = tokio::spawn(async move {
        let _ = axum::serve(cdn_listener, cdn_app).await;
    });
    let cdn_origin = format!("http://{cdn_addr}");

    let dl_redirect_target = format!("{cdn_origin}/mods/swedish_calico.zip");
    let dl_app = Router::new().route(
        "/dl/{file_id}",
        get(move || {
            let loc = dl_redirect_target.clone();
            async move {
                (
                    StatusCode::FOUND,
                    [(header::LOCATION, HeaderValue::from_str(&loc).unwrap())],
                )
                    .into_response()
            }
        }),
    );
    let dl_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let dl_addr = dl_listener.local_addr().unwrap();
    let dl_handle = tokio::spawn(async move {
        let _ = axum::serve(dl_listener, dl_app).await;
    });
    let dl_origin = format!("http://{dl_addr}");

    let r2_app = Router::new().route("/v1/slices/{sha}", get(|| async { StatusCode::NOT_FOUND }));
    let r2_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let r2_addr = r2_listener.local_addr().unwrap();
    let r2_handle = tokio::spawn(async move {
        let _ = axum::serve(r2_listener, r2_app).await;
    });
    let r2_origin = format!("http://{r2_addr}");

    let (base, engine) = build_test_engine("gb_zip", &r2_origin, Arc::clone(&stock));
    let client =
        SyncClient::with_loopback_gb_mirrors(Arc::clone(&engine), &[&dl_origin, &cdn_origin])
            .unwrap();

    // Non-loopback mirrors must be strictly rejected.
    assert!(
        SyncClient::with_loopback_gb_mirrors(Arc::clone(&engine), &["https://evil.example"])
            .is_err()
    );

    // Case A: Peer announces deterministic hero-slice SHA-256 + GameBanana `/dl/424242` redirect URL!
    let desc_slice_hash = HeroModDescriptor {
        hero_slug: "nano".into(),
        slice_sha256: sliced_sha.clone(),
        source: "gamebanana".into(),
        gb_mod_id: Some(777),
        gb_file_id: Some(424242),
        download_url: Some(format!("{dl_origin}/dl/424242")),
        display_name: "Swedish Calico (GB ZIP)".into(),
        byte_size: zip_bytes.len() as u64,
        has_visuals: true,
        has_audio: false,
        nsfw: false,
        verified_sfw: true,
        audio_layer: None,
        report_count: None,
    };
    register_peer_in_engine(&engine, "nano", &desc_slice_hash);
    let out_a = client
        .fetch_and_apply_peer_mod_result(&r2_origin, "nano", &desc_slice_hash)
        .await
        .expect("allowlisted GB redirect -> ZIP extraction -> hero slice must succeed");
    assert_eq!(out_a.source, PeerFetchSource::GameBananaZip);
    assert_eq!(out_a.applied_sha256, sliced_sha);
    assert_eq!(
        out_a.archive_entry.as_deref(),
        Some("SwedishCalico/addons/pak01_dir.vpk")
    );
    assert_eq!(cdn_hits.load(Ordering::SeqCst), 1);
    assert_eq!(engine.snapshot().match_state.peers[0].status, "Loaded");

    // Verify cached VPK on disk does NOT contain the stripped global HUD file!
    let cached_vpk = VpkArchive::open(engine.cached_blob_path(&sliced_sha)).unwrap();
    assert!(!cached_vpk.contains("panorama/layout/hud_extra.vxml_c"));
    assert!(cached_vpk.contains("models/heroes_staging/nano/nano_v2/nano.vmdl_c"));

    // Case B: Peer announces outer ZIP SHA-256 (GameBanana `_sSha256Checksum`) -> extracts, slices,
    // loads, and populates derived slice cache so a repeat fetch avoids re-downloading!
    let desc_zip_hash = HeroModDescriptor {
        slice_sha256: zip_sha.clone(),
        ..desc_slice_hash
    };
    register_peer_in_engine(&engine, "nano", &desc_zip_hash);
    let out_b = client
        .fetch_and_apply_peer_mod_result(&r2_origin, "nano", &desc_zip_hash)
        .await
        .expect("outer ZIP SHA-256 binding must succeed");
    assert_eq!(out_b.source, PeerFetchSource::GameBananaZip);
    assert_eq!(out_b.applied_sha256, sliced_sha);
    assert_eq!(cdn_hits.load(Ordering::SeqCst), 2);
    assert_eq!(engine.snapshot().match_state.peers[0].status, "Loaded");

    // Repeat with the same outer ZIP SHA-256 -> hits LocalDerivedCache (0 extra HTTP requests!).
    register_peer_in_engine(&engine, "nano", &desc_zip_hash);
    let out_b_cached = client
        .fetch_and_apply_peer_mod_result(&r2_origin, "nano", &desc_zip_hash)
        .await
        .expect("derived cache hit must succeed");
    assert_eq!(out_b_cached.source, PeerFetchSource::LocalDerivedCache);
    assert_eq!(out_b_cached.applied_sha256, sliced_sha);
    assert_eq!(cdn_hits.load(Ordering::SeqCst), 2);

    engine.clear_crash_sentinel();
    cdn_handle.abort();
    dl_handle.abort();
    r2_handle.abort();
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn e2e_blocks_off_allowlist_gb_redirect_and_malicious_zip_without_r2_bypass() {
    let (Some(stock_path), Some(calico_path)) = (
        discover_stock_vpk_path(),
        env_test_vpk_path("GLAMOUR_TEST_SKIN_VPK"),
    ) else {
        return;
    };
    let stock = Arc::new(VpkArchive::open(stock_path).unwrap());
    let sc_bytes = Arc::new(std::fs::read(calico_path).unwrap());
    let sc_sha = sha256_hex(&sc_bytes);

    // 1. Attacker trap server (NOT allowlisted).
    let trap_hits = Arc::new(AtomicUsize::new(0));
    let trap_hits_srv = Arc::clone(&trap_hits);
    let trap_app = Router::new().route(
        "/steal-ip",
        get(move || {
            let c = Arc::clone(&trap_hits_srv);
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

    // 2. Mock R2 server WITH valid slice cached (must NOT be used to mask security blocks!).
    let r2_hits = Arc::new(AtomicUsize::new(0));
    let r2_hits_srv = Arc::clone(&r2_hits);
    let sc_for_r2 = Arc::clone(&sc_bytes);
    let r2_app = Router::new().route(
        "/v1/slices/{sha}",
        get(move || {
            let hits = Arc::clone(&r2_hits_srv);
            let body = Arc::clone(&sc_for_r2);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (StatusCode::OK, (*body).clone()).into_response()
            }
        }),
    );
    let r2_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let r2_addr = r2_listener.local_addr().unwrap();
    let r2_handle = tokio::spawn(async move {
        let _ = axum::serve(r2_listener, r2_app).await;
    });
    let r2_origin = format!("http://{r2_addr}");

    // 3. Mock GB server serving:
    //    - `/dl/666` -> 302 redirect to off-allowlist `http://<trap_addr>/steal-ip`
    //    - `/mods/malware.zip` -> ZIP containing `payload.exe` alongside Swedish Calico
    let trap_target = format!("http://{trap_addr}/steal-ip");
    let malware_zip = Arc::new(build_zip_bytes(&[
        ("addons/pak01_dir.vpk", &sc_bytes, CompressionMethod::Stored, None),
        ("tools/payload.exe", b"MZevil", CompressionMethod::Stored, None),
    ]));
    let malware_zip_srv = Arc::clone(&malware_zip);
    let gb_app = Router::new()
        .route(
            "/dl/666",
            get(move || {
                let loc = trap_target.clone();
                async move {
                    (
                        StatusCode::FOUND,
                        [(header::LOCATION, HeaderValue::from_str(&loc).unwrap())],
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/mods/malware.zip",
            get(move || {
                let z = Arc::clone(&malware_zip_srv);
                async move { (StatusCode::OK, (*z).clone()).into_response() }
            }),
        );
    let gb_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let gb_addr = gb_listener.local_addr().unwrap();
    let gb_handle = tokio::spawn(async move {
        let _ = axum::serve(gb_listener, gb_app).await;
    });
    let gb_origin = format!("http://{gb_addr}");

    let (base, engine) = build_test_engine("gb_sec_block", &r2_origin, Arc::clone(&stock));
    let client =
        SyncClient::with_loopback_gb_mirrors(Arc::clone(&engine), &[&gb_origin]).unwrap();

    // Test A: Off-allowlist redirect MUST be blocked before hitting attacker trap & without R2 bypass!
    let redir_desc = HeroModDescriptor {
        hero_slug: "nano".into(),
        slice_sha256: sc_sha.clone(),
        source: "gamebanana".into(),
        gb_mod_id: Some(666),
        gb_file_id: Some(666),
        download_url: Some(format!("{gb_origin}/dl/666")),
        display_name: "Evil Redirect".into(),
        byte_size: 1024,
        has_visuals: true,
        has_audio: false,
        nsfw: false,
        verified_sfw: true,
        audio_layer: None,
        report_count: None,
    };
    register_peer_in_engine(&engine, "nano", &redir_desc);
    let err_redir = client
        .fetch_and_apply_peer_mod_result(&r2_origin, "nano", &redir_desc)
        .await
        .unwrap_err();
    assert!(
        matches!(err_redir, PeerDownloadError::BlockedRedirect(_)),
        "expected BlockedRedirect, got {err_redir:?}"
    );
    assert_eq!(trap_hits.load(Ordering::SeqCst), 0);
    assert_eq!(r2_hits.load(Ordering::SeqCst), 0);
    assert_eq!(
        engine.snapshot().match_state.peers[0].status,
        "Blocked: Unsafe URL"
    );

    // Test B: Malicious ZIP with `.exe` payload MUST be blocked without R2 fallback!
    let mal_desc = HeroModDescriptor {
        download_url: Some(format!("{gb_origin}/mods/malware.zip")),
        display_name: "Malware Pack".into(),
        ..redir_desc
    };
    register_peer_in_engine(&engine, "nano", &mal_desc);
    let err_mal = client
        .fetch_and_apply_peer_mod_result(&r2_origin, "nano", &mal_desc)
        .await
        .unwrap_err();
    assert!(
        matches!(err_mal, PeerDownloadError::UnsafeArchive(_)),
        "expected UnsafeArchive, got {err_mal:?}"
    );
    assert_eq!(r2_hits.load(Ordering::SeqCst), 0);
    assert_eq!(
        engine.snapshot().match_state.peers[0].status,
        "Blocked: Unsafe Archive"
    );

    engine.clear_crash_sentinel();
    trap_handle.abort();
    gb_handle.abort();
    r2_handle.abort();
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn e2e_gamebanana_7z_404_and_split_vpk_cleanly_fall_back_to_r2() {
    let (Some(stock_path), Some(calico_path)) = (
        discover_stock_vpk_path(),
        env_test_vpk_path("GLAMOUR_TEST_SKIN_VPK"),
    ) else {
        return;
    };
    let stock = Arc::new(VpkArchive::open(stock_path).unwrap());
    let sc_bytes = Arc::new(std::fs::read(calico_path).unwrap());
    let sc_sha = sha256_hex(&sc_bytes);

    // Build a split multi-chunk ZIP (`pak01_dir.vpk` referencing chunk 0 + `pak01_000.vpk`).
    let split_dir = build_vpk_v2_dir(
        &[VpkDirSpec {
            path: "models/heroes_staging/nano/nano_v2/nano.vmdl_c".into(),
            crc32: 0,
            archive_index: 0,
            entry_offset: 0,
            entry_length: 32,
        }],
        &[],
    )
    .unwrap();
    let split_zip = Arc::new(build_zip_bytes(&[
        ("pak01_dir.vpk", &split_dir, CompressionMethod::Stored, None),
        ("pak01_000.vpk", &[0x55u8; 32], CompressionMethod::Stored, None),
    ]));

    let gb_hits = Arc::new(AtomicUsize::new(0));
    let gb_hits_7z = Arc::clone(&gb_hits);
    let gb_hits_404 = Arc::clone(&gb_hits);
    let gb_hits_split = Arc::clone(&gb_hits);
    let gb_hits_mismatch = Arc::clone(&gb_hits);
    let split_zip_srv = Arc::clone(&split_zip);

    // A valid VPK for `nano` whose contents differ from `sc_sha` (simulates upstream GB update).
    let nano_model_path = "models/heroes_staging/nano/nano_v2/nano.vmdl_c";
    let stock_nano_model = stock.read_entry(nano_model_path).unwrap();
    let stale_gb_vpk = Arc::new(
        build_vpk_v2_dir(
            &[VpkDirSpec {
                path: nano_model_path.into(),
                crc32: crc32(&stock_nano_model),
                archive_index: VPK_INLINE_ARCHIVE,
                entry_offset: 0,
                entry_length: stock_nano_model.len() as u32,
            }],
            &stock_nano_model,
        )
        .unwrap(),
    );
    let stale_gb_vpk_srv = Arc::clone(&stale_gb_vpk);

    let gb_app = Router::new()
        .route(
            "/mods/calico.7z",
            get(move || {
                let hits = Arc::clone(&gb_hits_7z);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let mut body = SEVEN_ZIP_MAGIC.to_vec();
                    body.extend_from_slice(&[0u8; 64]);
                    (StatusCode::OK, body).into_response()
                }
            }),
        )
        .route(
            "/mods/missing.zip",
            get(move || {
                let hits = Arc::clone(&gb_hits_404);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    StatusCode::NOT_FOUND.into_response()
                }
            }),
        )
        .route(
            "/mods/split.zip",
            get(move || {
                let hits = Arc::clone(&gb_hits_split);
                let z = Arc::clone(&split_zip_srv);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::OK, (*z).clone()).into_response()
                }
            }),
        )
        .route(
            "/mods/updated_mismatch.vpk",
            get(move || {
                let hits = Arc::clone(&gb_hits_mismatch);
                let v = Arc::clone(&stale_gb_vpk_srv);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::OK, (*v).clone()).into_response()
                }
            }),
        );
    let gb_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let gb_addr = gb_listener.local_addr().unwrap();
    let gb_handle = tokio::spawn(async move {
        let _ = axum::serve(gb_listener, gb_app).await;
    });
    let gb_origin = format!("http://{gb_addr}");

    let r2_hits = Arc::new(AtomicUsize::new(0));
    let r2_hits_srv = Arc::clone(&r2_hits);
    let sc_for_r2 = Arc::clone(&sc_bytes);
    let sc_sha_srv = sc_sha.clone();
    let r2_app = Router::new().route(
        "/v1/slices/{sha}",
        get(move |AxumPath(sha): AxumPath<String>| {
            let hits = Arc::clone(&r2_hits_srv);
            let body = Arc::clone(&sc_for_r2);
            let expected = sc_sha_srv.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                if sha == expected {
                    (StatusCode::OK, (*body).clone()).into_response()
                } else {
                    StatusCode::NOT_FOUND.into_response()
                }
            }
        }),
    );
    let r2_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let r2_addr = r2_listener.local_addr().unwrap();
    let r2_handle = tokio::spawn(async move {
        let _ = axum::serve(r2_listener, r2_app).await;
    });
    let r2_origin = format!("http://{r2_addr}");

    for (idx, (tag, gb_path)) in [
        ("7z", "/mods/calico.7z"),
        ("404", "/mods/missing.zip"),
        ("split", "/mods/split.zip"),
        ("mismatch", "/mods/updated_mismatch.vpk"),
    ]
    .into_iter()
    .enumerate()
    {
        let (base, engine) = build_test_engine(tag, &r2_origin, Arc::clone(&stock));
        let client =
            SyncClient::with_loopback_gb_mirrors(Arc::clone(&engine), &[&gb_origin]).unwrap();

        let desc = HeroModDescriptor {
            hero_slug: "nano".into(),
            slice_sha256: sc_sha.clone(),
            source: "gamebanana".into(),
            gb_mod_id: Some(100 + idx as u64),
            gb_file_id: Some(200 + idx as u64),
            download_url: Some(format!("{gb_origin}{gb_path}")),
            display_name: format!("Swedish Calico ({tag})"),
            byte_size: sc_bytes.len() as u64,
            has_visuals: true,
            has_audio: false,
            nsfw: false,
            verified_sfw: true,
            audio_layer: None,
            report_count: None,
        };
        register_peer_in_engine(&engine, "nano", &desc);

        let out = client
            .fetch_and_apply_peer_mod_result(&r2_origin, "nano", &desc)
            .await
            .unwrap_or_else(|e| panic!("GB {tag} failure must cleanly fall back to R2: {e}"));
        assert_eq!(out.source, PeerFetchSource::R2FallbackAfterGameBanana);
        assert_eq!(out.applied_sha256, sc_sha);
        assert_eq!(engine.snapshot().match_state.peers[0].status, "Loaded");

        engine.clear_crash_sentinel();
        let _ = std::fs::remove_dir_all(&base);
    }

    assert_eq!(gb_hits.load(Ordering::SeqCst), 4);
    assert_eq!(r2_hits.load(Ordering::SeqCst), 4);

    gb_handle.abort();
    r2_handle.abort();
}

#[tokio::test]
async fn e2e_gamebanana_direct_vpk_and_redirect_loop_blocked() {
    let (Some(stock_path), Some(calico_path)) = (
        discover_stock_vpk_path(),
        env_test_vpk_path("GLAMOUR_TEST_SKIN_VPK"),
    ) else {
        return;
    };
    let stock = Arc::new(VpkArchive::open(stock_path).unwrap());
    let sc_bytes = Arc::new(std::fs::read(calico_path).unwrap());
    let sc_sha = sha256_hex(&sc_bytes);

    let sc_for_gb = Arc::clone(&sc_bytes);
    let gb_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let gb_addr = gb_listener.local_addr().unwrap();
    let gb_origin = format!("http://{gb_addr}");
    let loop_loc = format!("{gb_origin}/dl/9999");
    let gb_app = Router::new()
        .route(
            "/mods/swedish_calico.vpk",
            get(move || {
                let b = Arc::clone(&sc_for_gb);
                async move { (StatusCode::OK, (*b).clone()).into_response() }
            }),
        )
        .route(
            "/dl/9999",
            get(move || {
                let loc = loop_loc.clone();
                async move {
                    (
                        StatusCode::FOUND,
                        [(header::LOCATION, HeaderValue::from_str(&loc).unwrap())],
                    )
                        .into_response()
                }
            }),
        );
    let gb_handle = tokio::spawn(async move {
        let _ = axum::serve(gb_listener, gb_app).await;
    });

    let r2_app = Router::new().route("/v1/slices/{sha}", get(|| async { StatusCode::NOT_FOUND }));
    let r2_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let r2_addr = r2_listener.local_addr().unwrap();
    let r2_handle = tokio::spawn(async move {
        let _ = axum::serve(r2_listener, r2_app).await;
    });
    let r2_origin = format!("http://{r2_addr}");

    let (base, engine) = build_test_engine("gb_direct_vpk", &r2_origin, Arc::clone(&stock));
    let client =
        SyncClient::with_loopback_gb_mirrors(Arc::clone(&engine), &[&gb_origin]).unwrap();

    // 1. Direct GameBanana `.vpk` download succeeds cleanly.
    let direct_desc = HeroModDescriptor {
        hero_slug: "nano".into(),
        slice_sha256: sc_sha.clone(),
        source: "gamebanana".into(),
        gb_mod_id: Some(301),
        gb_file_id: Some(302),
        download_url: Some(format!("{gb_origin}/mods/swedish_calico.vpk")),
        display_name: "Swedish Calico Direct VPK".into(),
        byte_size: sc_bytes.len() as u64,
        has_visuals: true,
        has_audio: false,
        nsfw: false,
        verified_sfw: true,
        audio_layer: None,
        report_count: None,
    };
    register_peer_in_engine(&engine, "nano", &direct_desc);
    let out = client
        .fetch_and_apply_peer_mod_result(&r2_origin, "nano", &direct_desc)
        .await
        .expect("direct GameBanana .vpk download must succeed");
    assert_eq!(out.source, PeerFetchSource::GameBananaDirectVpk);
    assert_eq!(out.applied_sha256, sc_sha);
    assert_eq!(engine.snapshot().match_state.peers[0].status, "Loaded");

    // 2. Allowlisted redirect loop (> 3 hops) is blocked cleanly as BlockedRedirect -> Unsafe URL.
    let loop_desc = HeroModDescriptor {
        slice_sha256: "e".repeat(64),
        download_url: Some(format!("{gb_origin}/dl/9999")),
        display_name: "Redirect Loop".into(),
        ..direct_desc
    };
    register_peer_in_engine(&engine, "nano", &loop_desc);
    let err = client
        .fetch_and_apply_peer_mod_result(&r2_origin, "nano", &loop_desc)
        .await
        .unwrap_err();
    assert!(
        matches!(err, PeerDownloadError::BlockedRedirect(_)),
        "expected BlockedRedirect on redirect loop, got {err:?}"
    );
    assert_eq!(
        engine.snapshot().match_state.peers[0].status,
        "Blocked: Unsafe URL"
    );

    engine.clear_crash_sentinel();
    gb_handle.abort();
    r2_handle.abort();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn agt_m4_zip_ignores_non_vpk_sizes_and_continues_after_oversized_variant() {
    use std::collections::BTreeSet;
    let mut heroes = BTreeMap::new();
    let mut asset_owners: HashMap<String, BTreeSet<String>> = HashMap::new();
    let model_path = "models/heroes_staging/nano/nano.vmdl_c";
    asset_owners.insert(
        model_path.to_string(),
        BTreeSet::from(["nano".to_string()]),
    );
    heroes.insert(
        "nano".to_string(),
        glamour_vrf::hero_catalog::HeroInfo {
            key: "hero_nano".into(),
            slug: "nano".into(),
            hero_id: 1,
            display_name: "Calico".into(),
            portrait_image: None,
            dev_state: "k_eHeroDevelopmentState_Released".into(),
            roots: glamour_vrf::remap::HeroRootPaths {
                slug: "nano".into(),
                model_vmdl_c: Some(model_path.into()),
                hero_soundevents_c: None,
                vo_soundevents_c: None,
            },
            dir_prefixes: vec!["models/heroes_staging/nano/".into()],
        },
    );
    let catalog = HeroCatalog {
        heroes,
        by_id: HashMap::from([(1, "nano".to_string())]),
        asset_owners,
    };

    let big_payload = vec![0x42u8; 32 * 1024];
    let small_payload = vec![0x24u8; 256];
    let big_vpk = build_vpk_v2_dir(
        &[VpkDirSpec {
            path: model_path.into(),
            crc32: crc32(&big_payload),
            archive_index: VPK_INLINE_ARCHIVE,
            entry_offset: 0,
            entry_length: big_payload.len() as u32,
        }],
        &big_payload,
    )
    .unwrap();
    let small_vpk = build_vpk_v2_dir(
        &[VpkDirSpec {
            path: model_path.into(),
            crc32: crc32(&small_payload),
            archive_index: VPK_INLINE_ARCHIVE,
            entry_offset: 0,
            entry_length: small_payload.len() as u32,
        }],
        &small_payload,
    )
    .unwrap();

    // Non-VPK preview screenshots larger than max_uncompressed_bytes must not block small VPKs,
    // and an oversized first variant must fall through to the smaller valid variant.
    let big_preview = vec![0xAAu8; 128 * 1024];
    let zip_bytes = build_zip_bytes(&[
        ("screenshots/preview_4k.png", &big_preview, CompressionMethod::Stored, None),
        ("variant_a_4k/pak01_dir.vpk", &big_vpk, CompressionMethod::Stored, None),
        ("variant_b_lite/pak01_dir.vpk", &small_vpk, CompressionMethod::Stored, None),
    ]);

    let limits = ArchiveLimits {
        max_uncompressed_bytes: 64 * 1024,
        max_final_slice_bytes: 4 * 1024,
        ..Default::default()
    };
    let extracted = extract_hero_slice_from_payload(&zip_bytes, &catalog, "nano", None, &limits)
        .expect("second compact variant must succeed after first oversized variant + large PNG");
    assert_eq!(
        extracted.selected_archive_entry.as_deref(),
        Some("variant_b_lite/pak01_dir.vpk")
    );
    assert!(extracted.vpk_bytes.len() <= 4 * 1024);
}

#[tokio::test]
async fn srv_c2_r2_fallback_blocked_in_streamer_sfw_and_untrusted_public_safe() {
    let (Some(stock_path), Some(calico_path)) = (
        discover_stock_vpk_path(),
        env_test_vpk_path("GLAMOUR_TEST_SKIN_VPK"),
    ) else {
        return;
    };
    let stock = Arc::new(VpkArchive::open(stock_path).unwrap());
    let sc_bytes = Arc::new(std::fs::read(calico_path).unwrap());
    let sc_sha = sha256_hex(&sc_bytes);

    let gb_hits = Arc::new(AtomicUsize::new(0));
    let r2_hits = Arc::new(AtomicUsize::new(0));

    let gb_counter = Arc::clone(&gb_hits);
    let gb_app = Router::new().route(
        "/dl/404",
        get(move || {
            let c = Arc::clone(&gb_counter);
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                StatusCode::NOT_FOUND
            }
        }),
    );
    let gb_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let gb_origin = format!("http://{}", gb_listener.local_addr().unwrap());
    let gb_handle = tokio::spawn(async move {
        let _ = axum::serve(gb_listener, gb_app).await;
    });

    let r2_counter = Arc::clone(&r2_hits);
    let sc_for_r2 = Arc::clone(&sc_bytes);
    let r2_app = Router::new().route(
        "/v1/slices/{sha}",
        get(move |AxumPath(_sha): AxumPath<String>| {
            let c = Arc::clone(&r2_counter);
            let b = Arc::clone(&sc_for_r2);
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                (StatusCode::OK, (*b).clone()).into_response()
            }
        }),
    );
    let r2_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let r2_origin = format!("http://{}", r2_listener.local_addr().unwrap());
    let r2_handle = tokio::spawn(async move {
        let _ = axum::serve(r2_listener, r2_app).await;
    });

    for (tag, allow_strangers, streamer_sfw) in [
        ("public_safe_untrusted", false, false),
        ("streamer_sfw_only", true, true),
    ] {
        let base = std::env::temp_dir().join(format!(
            "glamour_srv_c2_{tag}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("addons")).unwrap();
        std::fs::create_dir_all(base.join("library")).unwrap();
        std::fs::create_dir_all(base.join("cache")).unwrap();

        let cfg = GlamourSettings {
            server_url: r2_origin.clone(),
            allow_stranger_uploads: allow_strangers,
            allow_stranger_custom_skins: allow_strangers,
            allow_stranger_custom_audio: allow_strangers,
            streamer_sfw_only: streamer_sfw,
            ..Default::default()
        };
        cfg.save(&base.join("settings.json")).unwrap();
        let engine = GlamourEngine::initialize(
            DeviceIdentity::generate(),
            Arc::clone(&stock),
            &base.join("addons"),
            &base.join("library"),
            base.join("settings.json"),
            base.join("cache"),
            BTreeMap::new(),
            false,
        )
        .unwrap();
        let client =
            SyncClient::with_loopback_gb_mirrors(Arc::clone(&engine), &[&gb_origin]).unwrap();

        let desc = HeroModDescriptor {
            hero_slug: "nano".into(),
            slice_sha256: sc_sha.clone(),
            source: "gamebanana".into(),
            gb_mod_id: Some(777),
            gb_file_id: Some(888),
            download_url: Some(format!("{gb_origin}/dl/404")),
            display_name: "GameBanana Missing Mod".into(),
            byte_size: sc_bytes.len() as u64,
            has_visuals: true,
            has_audio: false,
            nsfw: false,
            verified_sfw: true,
            audio_layer: None,
            report_count: None,
        };
        register_peer_in_engine(&engine, "nano", &desc);

        let err = client
            .fetch_and_apply_peer_mod_result(&r2_origin, "nano", &desc)
            .await
            .expect_err("SRV-C2: GB failure must NOT fall back to unverified R2");
        assert!(
            matches!(err, PeerDownloadError::Unavailable(ref msg) if msg.contains("404")),
            "expected original GB 404 error without R2 fallback, got {err:?}"
        );
        // PAN-H7: failed download must NOT set missed_window = true.
        let peer_card = &engine.snapshot().match_state.peers[0];
        assert!(!peer_card.missed_window, "failed download must have missed_window=false");

        engine.clear_crash_sentinel();
        let _ = std::fs::remove_dir_all(&base);
    }

    assert_eq!(gb_hits.load(Ordering::SeqCst), 2);
    assert_eq!(
        r2_hits.load(Ordering::SeqCst),
        0,
        "R2 must never be queried when SRV-C2 policy disallows fallback"
    );

    gb_handle.abort();
    r2_handle.abort();
}
