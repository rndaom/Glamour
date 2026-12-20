//! Comprehensive offline verification suite covering every `crates/glamour-agent/` audit item:
//! AGT-C1..C5, AGT-H1..H12, AGT-M1..M9, AGT-L1..L4, SRV-M6, SRV-L2, PAN-H3/H7/H8/M4/M6/L6/L7, PKG-01.
//!
//! Uses 100% synthetic VPK fixtures so every test runs fast and deterministically in CI without
//! requiring a local Deadlock installation.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message as AxumWsMsg, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post, put};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use glamour_agent::bridge_http::start_bridge_server_on_listener;
use glamour_agent::config::{
    HeroModDescriptor, PeerStateWire, RosterPlayerReport, SettingsPatch, GlamourSettings,
    UiCommand,
};
use glamour_agent::engine::{GlamourEngine, UiCommandEffect};
use glamour_agent::identity::{DeviceIdentity, random_session_token, sha256_hex, unix_now_secs};
use glamour_agent::library::LocalModLibrary;
use glamour_agent::load_panorama_files_with_bridge;
use glamour_agent::log_tailer::{MatchLifecycleEvent, parse_console_line, spawn_console_tailer};
use glamour_agent::sync_client::{SyncClient, sanitize_header_ascii};
use glamour_safety::validator::SafetyPolicy;
use glamour_vrf::hash::resource_id_hash;
use glamour_vrf::hero_catalog::HeroCatalog;
use glamour_vrf::kv3_ast::{Kv3Document, Kv3Node, Kv3Value};
use glamour_vrf::sound_switch::EIGHT_TRACK_SOUNDSTACK_PATH;
use glamour_vrf::vpk::{VPK_INLINE_ARCHIVE, VpkArchive, VpkDirSpec, build_vpk_v2_dir, crc32};
use glamour_vrf::vrf::{
    RESOURCE_HEADER_VERSION, RerEntry, VrfBlock, VrfResource, serialize_rerl,
};
use tokio::sync::{Notify, mpsc};

const TEST_HEROES: &[&str] = &[
    "atlas", "nano", "chrono", "inferno", "forge", "ghost", "haze", "bebop", "warden", "drifter",
    "viper", "mirage",
];

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(1);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "glamour_audit_{tag}_{}_{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn serialize_kv3(root: Kv3Node) -> Vec<u8> {
    Kv3Document {
        format_guid: [0u8; 16],
        comp_method: 0,
        root,
    }
    .serialize(false)
    .expect("serialize KV3")
}

fn build_vpk(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut specs = Vec::with_capacity(entries.len());
    let mut inline = Vec::new();
    for (path, bytes) in entries {
        specs.push(VpkDirSpec {
            path: (*path).to_string(),
            crc32: crc32(bytes),
            archive_index: VPK_INLINE_ARCHIVE,
            entry_offset: inline.len() as u32,
            entry_length: bytes.len() as u32,
        });
        inline.extend_from_slice(bytes);
    }
    build_vpk_v2_dir(&specs, &inline).expect("build synthetic VPK")
}

fn make_soundstack_bytes() -> Vec<u8> {
    let root = Kv3Node::object(vec![(
        "citadel_8track_parameters".into(),
        Kv3Node::object(vec![(
            "operators".into(),
            Kv3Node::array(vec![
                Kv3Node::object(vec![
                    ("name".into(), Kv3Node::string("public")),
                    ("operator".into(), Kv3Node::string("util_null")),
                    (
                        "operator_variables".into(),
                        Kv3Node::object(vec![(
                            "vsnd_files_field_name_track_1".into(),
                            Kv3Node::object(vec![
                                ("data_type".into(), Kv3Node::string("string")),
                                ("value".into(), Kv3Node::string("vsnd_files")),
                            ]),
                        )]),
                    ),
                ]),
                Kv3Node::object(vec![
                    ("name".into(), Kv3Node::string("track1_parameters")),
                    ("operator".into(), Kv3Node::string("soundevent_param")),
                    ("vsnd_files_field_name".into(), Kv3Node::string("vsnd_files")),
                ]),
            ]),
        )]),
    )]);
    VrfResource {
        header_version: RESOURCE_HEADER_VERSION,
        resource_version: 1,
        blocks: vec![VrfBlock {
            tag: *b"DATA",
            data: serialize_kv3(root),
        }],
        trailing_data: Vec::new(),
    }
    .serialize()
    .unwrap()
}

fn make_heroes_vdata(slugs: &[&str]) -> Vec<u8> {
    let mut entries = Vec::with_capacity(slugs.len());
    for (idx, slug) in slugs.iter().enumerate() {
        entries.push((
            format!("hero_{slug}"),
            Kv3Node::object(vec![
                (
                    "m_HeroID".into(),
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::Int32((idx + 1) as i32),
                    },
                ),
                ("m_bDisabled".into(), Kv3Node::bool(false)),
                (
                    "m_eHeroDevelopmentState".into(),
                    Kv3Node::string("k_eHeroDevelopmentState_Released"),
                ),
                (
                    "m_strModelName".into(),
                    Kv3Node::string(format!("models/heroes_staging/{slug}/{slug}.vmdl")),
                ),
                (
                    "m_hGameSoundEventScript".into(),
                    Kv3Node::string(format!("soundevents/hero/{slug}.vsndevts")),
                ),
            ]),
        ));
    }
    VrfResource {
        header_version: RESOURCE_HEADER_VERSION,
        resource_version: 1,
        blocks: vec![VrfBlock {
            tag: *b"DATA",
            data: serialize_kv3(Kv3Node::object(entries)),
        }],
        trailing_data: Vec::new(),
    }
    .serialize()
    .unwrap()
}

fn make_model_bytes(slug: &str, variant: &str) -> Vec<u8> {
    let mat_logical = format!("models/heroes_staging/{slug}/materials/{slug}_body.vmat");
    let rerl = serialize_rerl(&[RerEntry {
        resource_id: resource_id_hash(&mat_logical),
        path: mat_logical.clone(),
        flags: 0,
    }])
    .unwrap();
    let mdat_root = Kv3Node::object(vec![(
        "m_sceneObjects".into(),
        Kv3Node::array(vec![Kv3Node::object(vec![
            (
                "m_vMinBounds".into(),
                Kv3Node::array(vec![
                    Kv3Node::double(-20.0),
                    Kv3Node::double(-20.0),
                    Kv3Node::double(0.0),
                ]),
            ),
            (
                "m_vMaxBounds".into(),
                Kv3Node::array(vec![
                    Kv3Node::double(20.0),
                    Kv3Node::double(20.0),
                    Kv3Node::double(72.0),
                ]),
            ),
            (
                "m_drawCalls".into(),
                Kv3Node::array(vec![Kv3Node::object(vec![
                    (
                        "m_nVertexCount".into(),
                        Kv3Node {
                            flag: 0,
                            value: Kv3Value::Int64(256),
                        },
                    ),
                    (
                        "m_nIndexCount".into(),
                        Kv3Node {
                            flag: 0,
                            value: Kv3Value::Int64(384),
                        },
                    ),
                    (
                        "m_nStartIndex".into(),
                        Kv3Node {
                            flag: 0,
                            value: Kv3Value::Int64(0),
                        },
                    ),
                    (
                        "m_nBaseVertex".into(),
                        Kv3Node {
                            flag: 0,
                            value: Kv3Value::Int64(0),
                        },
                    ),
                    ("m_material".into(), Kv3Node::string(mat_logical)),
                ])]),
            ),
        ])]),
    )]);
    let data_root = Kv3Node::object(vec![
        ("m_name".into(), Kv3Node::string(slug)),
        ("glamour_variant".into(), Kv3Node::string(variant)),
    ]);
    VrfResource {
        header_version: RESOURCE_HEADER_VERSION,
        resource_version: 1,
        blocks: vec![
            VrfBlock {
                tag: *b"RERL",
                data: rerl,
            },
            VrfBlock {
                tag: *b"DATA",
                data: serialize_kv3(data_root),
            },
            VrfBlock {
                tag: *b"MDAT",
                data: serialize_kv3(mdat_root),
            },
        ],
        trailing_data: Vec::new(),
    }
    .serialize()
    .unwrap()
}

fn make_material_bytes(slug: &str, variant: &str, invisible_cheat: bool) -> Vec<u8> {
    let data_root = Kv3Node::object(vec![
        ("m_shaderName".into(), Kv3Node::string("citadel_character.vfx")),
        ("glamour_hero".into(), Kv3Node::string(slug)),
        ("glamour_variant".into(), Kv3Node::string(variant)),
        (
            "m_intParams".into(),
            Kv3Node::array(vec![Kv3Node::object(vec![
                ("m_name".into(), Kv3Node::string("F_TRANSLUCENT")),
                (
                    "m_nValue".into(),
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::Int32(if invisible_cheat { 1 } else { 0 }),
                    },
                ),
            ])]),
        ),
        (
            "m_floatParams".into(),
            Kv3Node::array(vec![Kv3Node::object(vec![
                ("m_name".into(), Kv3Node::string("g_flOpacityScale1")),
                (
                    "m_flValue".into(),
                    Kv3Node::double(if invisible_cheat { 0.0 } else { 1.0 }),
                ),
            ])]),
        ),
    ]);
    VrfResource {
        header_version: RESOURCE_HEADER_VERSION,
        resource_version: 1,
        blocks: vec![VrfBlock {
            tag: *b"DATA",
            data: serialize_kv3(data_root),
        }],
        trailing_data: Vec::new(),
    }
    .serialize()
    .unwrap()
}

fn make_soundevent_bytes(slug: &str) -> Vec<u8> {
    let root = Kv3Node::object(vec![(
        format!("Hero_{slug}.Cast"),
        Kv3Node::object(vec![
            ("type".into(), Kv3Node::string("citadel_default_3d")),
            (
                "vsnd_files".into(),
                Kv3Node::string(format!("sounds/abilities/{slug}/cast.vsnd")),
            ),
        ]),
    )]);
    VrfResource {
        header_version: RESOURCE_HEADER_VERSION,
        resource_version: 1,
        blocks: vec![VrfBlock {
            tag: *b"DATA",
            data: serialize_kv3(root),
        }],
        trailing_data: Vec::new(),
    }
    .serialize()
    .unwrap()
}

fn make_pcm16_vsnd_bytes(amplitude: i16, extra_trailing_marker: Option<&[u8]>) -> Vec<u8> {
    let sample_rate: u32 = 22050;
    let sample_count: u32 = 2205;
    let mut pcm = Vec::with_capacity((sample_count as usize) * 2);
    for i in 0..sample_count {
        let sample = if i % 2 == 0 { amplitude } else { -amplitude };
        pcm.extend_from_slice(&sample.to_le_bytes());
    }
    let streaming_size = pcm.len() as u32;
    if let Some(marker) = extra_trailing_marker {
        pcm.extend_from_slice(marker);
    }

    let ctrl_root = Kv3Node::object(vec![
        ("_class".into(), Kv3Node::string("CVoiceContainerDefault")),
        (
            "m_vSound".into(),
            Kv3Node::object(vec![
                ("m_nFormat".into(), Kv3Node::string("PCM16")),
                (
                    "m_nBits".into(),
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::UInt32(16),
                    },
                ),
                (
                    "m_nRate".into(),
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::UInt32(sample_rate),
                    },
                ),
                (
                    "m_nChannels".into(),
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::UInt32(1),
                    },
                ),
                (
                    "m_nLoopStart".into(),
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::Int32(-1),
                    },
                ),
                (
                    "m_flDuration".into(),
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::Float(0.1),
                    },
                ),
                (
                    "m_nSampleCount".into(),
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::UInt32(sample_count),
                    },
                ),
                (
                    "m_nStreamingSize".into(),
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::UInt32(streaming_size),
                    },
                ),
            ]),
        ),
    ]);
    VrfResource {
        header_version: RESOURCE_HEADER_VERSION,
        resource_version: 1,
        blocks: vec![VrfBlock {
            tag: *b"CTRL",
            data: serialize_kv3(ctrl_root),
        }],
        trailing_data: pcm,
    }
    .serialize()
    .unwrap()
}

fn build_synthetic_stock(dir: &Path) -> Arc<VpkArchive> {
    let mut owned: Vec<(String, Vec<u8>)> = vec![
        (EIGHT_TRACK_SOUNDSTACK_PATH.to_string(), make_soundstack_bytes()),
        ("scripts/heroes.vdata_c".to_string(), make_heroes_vdata(TEST_HEROES)),
    ];
    for slug in TEST_HEROES {
        owned.push((
            format!("models/heroes_staging/{slug}/{slug}.vmdl_c"),
            make_model_bytes(slug, "stock"),
        ));
        owned.push((
            format!("models/heroes_staging/{slug}/materials/{slug}_body.vmat_c"),
            make_material_bytes(slug, "stock", false),
        ));
        owned.push((
            format!("soundevents/hero/{slug}.vsndevts_c"),
            make_soundevent_bytes(slug),
        ));
        owned.push((
            format!("sounds/abilities/{slug}/cast.vsnd_c"),
            make_pcm16_vsnd_bytes(1000, None),
        ));
    }
    let refs: Vec<(&str, &[u8])> = owned.iter().map(|(k, v)| (k.as_str(), v.as_slice())).collect();
    let vpk_path = dir.join("pak01_dir.vpk");
    std::fs::write(&vpk_path, build_vpk(&refs)).unwrap();
    Arc::new(VpkArchive::open(vpk_path).unwrap())
}

fn build_skin_vpk(slug: &str, variant: &str, invisible_cheat: bool) -> Vec<u8> {
    let model = make_model_bytes(slug, variant);
    let mat = make_material_bytes(slug, variant, invisible_cheat);
    let model_p = format!("models/heroes_staging/{slug}/{slug}.vmdl_c");
    let mat_p = format!("models/heroes_staging/{slug}/materials/{slug}_body.vmat_c");
    build_vpk(&[(&model_p, &model), (&mat_p, &mat)])
}

fn build_audio_vpk(slug: &str, amplitude: i16, trailing_marker: Option<&[u8]>) -> Vec<u8> {
    let vsnd = make_pcm16_vsnd_bytes(amplitude, trailing_marker);
    let p = format!("sounds/abilities/{slug}/cast.vsnd_c");
    build_vpk(&[(&p, &vsnd)])
}

fn init_engine(
    base: &Path,
    stock: Arc<VpkArchive>,
    settings: GlamourSettings,
) -> Arc<GlamourEngine> {
    let addons = base.join("addons");
    let library = base.join("library");
    let cache = base.join("cache");
    std::fs::create_dir_all(&addons).unwrap();
    std::fs::create_dir_all(&library).unwrap();
    std::fs::create_dir_all(&cache).unwrap();
    let cfg_path = base.join("settings.json");
    settings.save(&cfg_path).unwrap();
    GlamourEngine::initialize(
        DeviceIdentity::generate(),
        stock,
        &addons,
        &library,
        cfg_path,
        cache,
        BTreeMap::new(),
        false,
    )
    .unwrap()
}

fn make_descriptor(
    hero_slug: &str,
    sha: &str,
    bytes_len: u64,
    has_visuals: bool,
    has_audio: bool,
    source: &str,
    verified_sfw: bool,
) -> HeroModDescriptor {
    HeroModDescriptor {
        hero_slug: hero_slug.to_string(),
        slice_sha256: sha.to_string(),
        source: source.to_string(),
        gb_mod_id: None,
        gb_file_id: None,
        download_url: None,
        display_name: format!("{hero_slug}_mod"),
        byte_size: bytes_len,
        has_visuals,
        has_audio,
        nsfw: false,
        verified_sfw,
        audio_layer: None,
        report_count: None,
    }
}

fn read_hero_audio_slot_bytes(engine: &GlamourEngine, slug: &str, sound_gen: u8) -> Vec<u8> {
    let plan = engine.sound_plans.get(slug).unwrap();
    let stem = plan
        .stock_to_slot_stem
        .get(&format!("sounds/abilities/{slug}/cast.vsnd"))
        .unwrap();
    let slot_path = format!("sounds/glamour/{slug}/r{sound_gen}/{stem}_c");
    let (chunk_idx, slot) = engine.bank.locate_slot(slug, &slot_path).unwrap();
    engine
        .bank
        .read_logical_slot(chunk_idx, slot, slot.logical_capacity())
}

fn read_hero_model_rerl_paths(engine: &GlamourEngine, slug: &str) -> Vec<String> {
    let (chunk_idx, chunk) = engine
        .bank
        .chunks
        .iter()
        .enumerate()
        .find(|(_, c)| c.slug == slug)
        .unwrap();
    let model_path = format!("models/heroes_staging/{slug}/{slug}.vmdl_c");
    let slot = chunk.slots.iter().find(|s| s.path == model_path).unwrap();
    let bytes = engine
        .bank
        .read_logical_slot(chunk_idx, slot, slot.logical_capacity());
    let vrf = VrfResource::parse(&bytes).unwrap();
    vrf.rerl_entries()
        .unwrap()
        .into_iter()
        .map(|e| e.path)
        .collect()
}

#[test]
fn agt_c1_audio_cdr_preserved_on_rotation_and_blocked_vpk_never_cached_or_mounted() {
    let base = unique_dir("agt_c1");
    let stock = build_synthetic_stock(&base);
    let settings = GlamourSettings {
        allow_stranger_uploads: true,
        allow_stranger_custom_skins: true,
        allow_stranger_custom_audio: true,
        ..Default::default()
    };
    let engine = init_engine(&base, stock, settings);

    let _ = engine.on_match_found("1001".into());

    // 1. Safety-blocked invisible cheat skin must NEVER be written to blobs/ or mounted on Hide->Unhide.
    let cheat_vpk = build_skin_vpk("atlas", "cheat", true);
    let cheat_sha = sha256_hex(&cheat_vpk);
    let cheat_desc = make_descriptor("atlas", &cheat_sha, cheat_vpk.len() as u64, true, false, "r2", false);

    // 2. Valid audio peer VPK with trailing untrusted bytes past `m_nStreamingSize` (stripped by Audio CDR).
    let marker = b"UNTRUSTED_TRAILING_CDR_MARKER_9999";
    let audio_vpk = build_audio_vpk("nano", 3000, Some(marker));
    let audio_sha = sha256_hex(&audio_vpk);
    let audio_desc = make_descriptor("nano", &audio_sha, audio_vpk.len() as u64, false, true, "r2", false);

    let needed = engine.process_room_state(
        &[
            PeerStateWire {
                device_id: "peer_cheat".into(),
                roster_heroes: vec!["atlas".into()],
                confirmed_hero: Some("atlas".into()),
                mods: BTreeMap::from([("atlas".into(), cheat_desc)]),
            },
            PeerStateWire {
                device_id: "peer_audio".into(),
                roster_heroes: vec!["nano".into()],
                confirmed_hero: Some("nano".into()),
                mods: BTreeMap::from([("nano".into(), audio_desc)]),
            },
        ],
        Instant::now() + Duration::from_secs(5),
    );
    assert_eq!(needed.len(), 2);

    // Apply cheat VPK -> must fail safety & NOT persist blob to disk.
    let ok_cheat = engine
        .apply_downloaded_peer_mod("atlas", &cheat_sha, &cheat_vpk)
        .unwrap();
    assert!(!ok_cheat);
    assert!(
        !engine.cached_blob_path(&cheat_sha).exists(),
        "safety-blocked peer VPK must NEVER be written to blobs/"
    );
    let snap = engine.snapshot();
    let cheat_card = snap.match_state.peers.iter().find(|p| p.hero_slug == "atlas").unwrap();
    assert_eq!(cheat_card.status, "Blocked: Safety");

    // Hide -> Unhide on the safety-blocked peer MUST NOT flip it to Loaded or mount it!
    engine
        .handle_ui_command(UiCommand::SetPeerOverride {
            peer_id: "peer_cheat".into(),
            hidden: Some(true),
            muted: None,
            trusted: None,
        })
        .unwrap();
    engine
        .handle_ui_command(UiCommand::SetPeerOverride {
            peer_id: "peer_cheat".into(),
            hidden: Some(false),
            muted: None,
            trusted: None,
        })
        .unwrap();
    assert!(
        read_hero_model_rerl_paths(&engine, "atlas")
            .iter()
            .all(|p| !p.contains("glamour")),
        "unhiding a safety-blocked peer must NEVER mount its unverified skin"
    );

    // Apply audio VPK -> Audio CDR must strip `marker` on initial mount...
    let ok_audio = engine
        .apply_downloaded_peer_mod("nano", &audio_sha, &audio_vpk)
        .unwrap();
    assert!(ok_audio);
    let gen0 = engine.sound_gen();
    let mounted0 = read_hero_audio_slot_bytes(&engine, "nano", gen0);
    let active_sound = || {
        engine.bank.active_hero_state("nano").unwrap().files.into_iter()
            .find(|(path, _)| path.ends_with(".vsnd_c")).unwrap().1
    };
    let first_buffer = active_sound();
    assert!(
        !mounted0.windows(marker.len()).any(|w| w == marker),
        "initial peer audio mount must be disarmed by Audio CDR"
    );

    // Muting a blocked peer cannot change any audio.
    engine
        .handle_ui_command(UiCommand::SetPeerOverride {
            peer_id: "peer_cheat".into(),
            hidden: None,
            muted: Some(true),
            trusted: None,
        })
        .unwrap();
    let gen1 = engine.sound_gen();
    assert_eq!(gen1, gen0);
    let mounted1 = read_hero_audio_slot_bytes(&engine, "nano", gen1);
    assert_eq!(mounted1, mounted0);
    assert!(Arc::ptr_eq(&first_buffer, &active_sound()),
        "muting a blocked peer must reuse the verified sound buffer");
    assert!(
        !mounted1.windows(marker.len()).any(|w| w == marker),
        "audio rotation (reapply_hero_audio_only) must STILL mount CDR-disarmed bytes"
    );

    // ...AND after Hide -> Unhide (`reapply_hero_effective_state`)!
    engine
        .handle_ui_command(UiCommand::SetPeerOverride {
            peer_id: "peer_audio".into(),
            hidden: Some(true),
            muted: None,
            trusted: None,
        })
        .unwrap();
    engine
        .handle_ui_command(UiCommand::SetPeerOverride {
            peer_id: "peer_audio".into(),
            hidden: Some(false),
            muted: None,
            trusted: None,
        })
        .unwrap();
    let mounted2 = read_hero_audio_slot_bytes(&engine, "nano", engine.sound_gen());
    assert_eq!(mounted2, mounted0);
    assert!(
        !mounted2.windows(marker.len()).any(|w| w == marker),
        "Hide->Unhide (reapply_hero_effective_state) must STILL mount CDR-disarmed bytes"
    );

    // A structurally valid but different cached VPK must not inherit the old verification.
    for hidden in [true, false] {
        if !hidden {
            std::fs::write(engine.cached_blob_path(&audio_sha), build_audio_vpk("nano", 4700, None)).unwrap();
        }
        engine.handle_ui_command(UiCommand::SetPeerOverride {
            peer_id: "peer_audio".into(),
            hidden: Some(hidden),
            muted: None,
            trusted: None,
        }).unwrap();
    }
    assert!(engine.bank.active_hero_state("nano").is_none());
    let snap = engine.snapshot();
    let peer = snap.match_state.peers.iter().find(|p| p.hero_slug == "nano").unwrap();
    assert_eq!(peer.status, "Blocked: Hash Mismatch");

    engine.clear_crash_sentinel();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn agt_c2_repeated_room_state_does_not_duplicate_downloads_or_rearm_gates() {
    let base = unique_dir("agt_c2");
    let stock = build_synthetic_stock(&base);
    let engine = init_engine(
        &base,
        stock,
        GlamourSettings {
            allow_stranger_uploads: true,
            allow_stranger_custom_skins: true,
            allow_stranger_custom_audio: true,
            ..Default::default()
        },
    );
    let _ = engine.on_match_found("2001".into());

    let skin_vpk = build_skin_vpk("atlas", "peer_v1", false);
    let skin_sha = sha256_hex(&skin_vpk);
    let desc = make_descriptor("atlas", &skin_sha, skin_vpk.len() as u64, true, false, "r2", false);
    let wire = vec![PeerStateWire {
        device_id: "peer_a".into(),
        roster_heroes: vec!["atlas".into()],
        confirmed_hero: Some("atlas".into()),
        mods: BTreeMap::from([("atlas".into(), desc)]),
    }];

    // First room_state triggers 1 download.
    let first = engine.process_room_state(&wire, Instant::now() + Duration::from_secs(5));
    assert_eq!(first.len(), 1);

    // Repeated room_state while Downloading MUST return 0!
    for _ in 0..4 {
        let dup = engine.process_room_state(&wire, Instant::now() + Duration::from_secs(5));
        assert!(dup.is_empty(), "repeated room_state while Downloading must not re-fetch");
    }

    // After Loaded, repeated room_state MUST still return 0 and preserve Loaded!
    assert!(engine.apply_downloaded_peer_mod("atlas", &skin_sha, &skin_vpk).unwrap());
    let after_load = engine.process_room_state(&wire, Instant::now() + Duration::from_secs(5));
    assert!(after_load.is_empty());
    assert_eq!(engine.snapshot().match_state.peers[0].status, "Loaded");

    engine.clear_crash_sentinel();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn agt_c3_and_m2_match_epoch_guards_stale_downloads_and_gate_guard_releases_on_error() {
    let base = unique_dir("agt_c3");
    let stock = build_synthetic_stock(&base);
    let engine = init_engine(
        &base,
        stock,
        GlamourSettings {
            allow_stranger_uploads: true,
            allow_stranger_custom_skins: true,
            allow_stranger_custom_audio: true,
            ..Default::default()
        },
    );

    // Match 1
    let _ = engine.on_match_found("match_1".into());
    let epoch1 = engine.match_epoch();
    let vpk1 = build_skin_vpk("atlas", "m1", false);
    let sha1 = sha256_hex(&vpk1);
    let desc1 = make_descriptor("atlas", &sha1, vpk1.len() as u64, true, false, "r2", false);
    let _ = engine.process_room_state(
        &[PeerStateWire {
            device_id: "peer_m1".into(),
            roster_heroes: vec!["atlas".into()],
            confirmed_hero: Some("atlas".into()),
            mods: BTreeMap::from([("atlas".into(), desc1)]),
        }],
        Instant::now() + Duration::from_secs(5),
    );

    // Transition directly to Match 2 with a different peer on atlas!
    let _ = engine.on_match_found("match_2".into());
    let epoch2 = engine.match_epoch();
    assert!(epoch2 > epoch1);
    let vpk2 = build_skin_vpk("atlas", "m2", false);
    let sha2 = sha256_hex(&vpk2);
    let desc2 = make_descriptor("atlas", &sha2, vpk2.len() as u64, true, false, "r2", false);
    let _ = engine.process_room_state(
        &[PeerStateWire {
            device_id: "peer_m2".into(),
            roster_heroes: vec!["atlas".into()],
            confirmed_hero: Some("atlas".into()),
            mods: BTreeMap::from([("atlas".into(), desc2)]),
        }],
        Instant::now() + Duration::from_secs(5),
    );

    // Stale Match 1 download finishes during Match 2 -> MUST be ignored!
    let applied_stale = engine
        .apply_downloaded_peer_mod_for_epoch(
            epoch1,
            Some("peer_m1"),
            Some(&sha1),
            "atlas",
            &sha1,
            &vpk1,
        )
        .unwrap();
    assert!(!applied_stale, "stale Match 1 download must be discarded in Match 2");
    assert_eq!(engine.snapshot().match_state.peers[0].peer_id, "peer_m2");
    assert_eq!(engine.snapshot().match_state.peers[0].status, "Downloading");

    // Corrupt VPK for Match 2 -> HeroSyncGateGuard releases gate and sets Blocked: Corrupt VPK (missed_window=false).
    let corrupt_bytes = b"not a valid vpk file";
    let corrupt_sha = sha256_hex(corrupt_bytes);
    let _ = engine.on_match_found("match_3".into());
    let epoch3 = engine.match_epoch();
    let corrupt_desc = make_descriptor(
        "atlas",
        &corrupt_sha,
        corrupt_bytes.len() as u64,
        true,
        false,
        "r2",
        false,
    );
    let _ = engine.process_room_state(
        &[PeerStateWire {
            device_id: "peer_m3".into(),
            roster_heroes: vec!["atlas".into()],
            confirmed_hero: Some("atlas".into()),
            mods: BTreeMap::from([("atlas".into(), corrupt_desc)]),
        }],
        Instant::now() + Duration::from_secs(10),
    );
    let ok_corrupt = engine
        .apply_downloaded_peer_mod_for_epoch(
            epoch3,
            Some("peer_m3"),
            Some(&corrupt_sha),
            "atlas",
            &corrupt_sha,
            corrupt_bytes,
        )
        .unwrap();
    assert!(!ok_corrupt);
    let card = &engine.snapshot().match_state.peers[0];
    assert_eq!(card.status, "Blocked: Corrupt VPK");
    assert!(!card.missed_window);

    // Mid-download Hide + Mute keeps status Hidden and does not mount into bank.
    let _ = engine.on_match_found("match_4".into());
    let epoch4 = engine.match_epoch();
    let desc4 = make_descriptor("atlas", &sha2, vpk2.len() as u64, true, false, "r2", false);
    let _ = engine.process_room_state(
        &[PeerStateWire {
            device_id: "peer_m4".into(),
            roster_heroes: vec!["atlas".into()],
            confirmed_hero: Some("atlas".into()),
            mods: BTreeMap::from([("atlas".into(), desc4)]),
        }],
        Instant::now() + Duration::from_secs(5),
    );
    engine
        .handle_ui_command(UiCommand::SetPeerOverride {
            peer_id: "peer_m4".into(),
            hidden: Some(true),
            muted: Some(true),
            trusted: None,
        })
        .unwrap();
    let _ = engine
        .apply_downloaded_peer_mod_for_epoch(
            epoch4,
            Some("peer_m4"),
            Some(&sha2),
            "atlas",
            &sha2,
            &vpk2,
        )
        .unwrap();
    assert_eq!(engine.snapshot().match_state.peers[0].status, "Hidden");

    engine.clear_crash_sentinel();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn agt_c4_m7_server_url_override_clamps_corrupt_backup_and_key_perms() {
    let base = unique_dir("agt_c4_m7");
    let stock = build_synthetic_stock(&base);

    // 1. Corrupt settings.json is backed up to .corrupt.bak before reset.
    let bad_cfg = base.join("corrupt_settings.json");
    std::fs::write(&bad_cfg, "{ broken json !!!").unwrap();
    let loaded = GlamourSettings::load_or_default(&bad_cfg);
    assert!(loaded.enabled);
    assert!(
        base.join("corrupt_settings.json.corrupt.bak").exists(),
        "corrupt settings.json must be backed up before resetting"
    );

    // 2. Clamps on load: wait_ms 1000..=10000, cache_cap_mb 256..=32768.
    let out_of_range = base.join("range_settings.json");
    std::fs::write(
        &out_of_range,
        r#"{"maxDownloadWaitMs": 50, "cacheCapMb": 999999}"#,
    )
    .unwrap();
    let clamped = GlamourSettings::load_or_default(&out_of_range);
    assert_eq!(clamped.max_download_wait_ms, 1000);
    assert_eq!(clamped.cache_cap_mb, 32768);

    // 3. Corrupt device.key is backed up and recreated with 0600 on Unix.
    let key_path = base.join("device.key");
    std::fs::write(&key_path, "not-valid-hex").unwrap();
    let id = DeviceIdentity::load_or_create(&key_path).unwrap();
    assert_eq!(id.pub_key_hex.len(), 64);
    assert!(base.join("device.key.corrupt.bak").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "device.key must be created with 0600 permissions");
    }

    // 4. set_server_url_override changes in-memory URL WITHOUT overwriting settings.json.
    let eng = init_engine(
        &base,
        stock,
        GlamourSettings {
            server_url: "https://saved.example".into(),
            ..Default::default()
        },
    );
    eng.set_server_url_override("https://cli-override.example");
    assert_eq!(eng.settings().server_url, "https://cli-override.example");
    let disk_after = GlamourSettings::load_or_default(&base.join("settings.json"));
    assert_eq!(
        disk_after.server_url, "https://saved.example",
        "CLI --server-url override must NOT overwrite persisted settings.json"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn agt_c5_l3_crash_sentinel_clean_flag_and_quarantine_recovery() {
    let base = unique_dir("agt_c5");
    let stock = build_synthetic_stock(&base);
    let engine = init_engine(
        &base,
        Arc::clone(&stock),
        GlamourSettings {
            allow_stranger_uploads: true,
            allow_stranger_custom_skins: true,
            allow_stranger_custom_audio: true,
            ..Default::default()
        },
    );

    let _ = engine.on_match_found("crash_match".into());
    let skin_vpk = build_skin_vpk("atlas", "crasher", false);
    let skin_sha = sha256_hex(&skin_vpk);
    let desc = make_descriptor("atlas", &skin_sha, skin_vpk.len() as u64, true, false, "r2", false);
    let peers = [PeerStateWire {
        device_id: "peer_crash".into(),
        roster_heroes: vec!["atlas".into()],
        confirmed_hero: Some("atlas".into()),
        mods: BTreeMap::from([("atlas".into(), desc)]),
    }];
    let _ = engine.process_room_state(&peers, Instant::now() + Duration::from_secs(5));
    assert!(engine.apply_downloaded_peer_mod("atlas", &skin_sha, &skin_vpk).unwrap());

    let sentinel_path = base.join("cache/active_peers.json");
    assert!(sentinel_path.exists(), "mounted peer must write active_peers.json sentinel");

    let read_skin = |engine: &GlamourEngine| {
        let path = "models/heroes_staging/atlas/atlas.vmdl_c";
        let (idx, slot) = engine.bank.locate_slot("atlas", path).unwrap();
        assert_eq!(engine.bank.read_logical_slot(idx, slot, 32).len(), 32);
    };
    read_skin(&engine);

    // Call /api/shutdown?clean=false -> sets clean_exit=false so main() preserves sentinel!
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let token = random_session_token();
    let notify = Arc::new(Notify::new());
    let clean_exit = Arc::new(AtomicBool::new(true));
    let sync = SyncClient::new(Arc::clone(&engine));
    let (addr, handle) = start_bridge_server_on_listener(
        listener,
        Arc::clone(&engine),
        sync,
        token.clone(),
        None,
        Some(Arc::clone(&notify)),
        Some(Arc::clone(&clean_exit)),
    )
    .unwrap();

    let http = reqwest::Client::new();
    let resp = http
        .post(format!(
            "http://{addr}/api/shutdown?token={token}&clean=false"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(!clean_exit.load(Ordering::Acquire), "clean=false must clear clean_exit flag");
    engine.finish_crash_sentinel(false);
    engine.on_match_ended();
    assert!(sentinel_path.exists(), "a late teardown must not erase crash recovery");
    handle.abort();
    drop(engine);

    let launch = || GlamourEngine::initialize(
        DeviceIdentity::generate(), stock.clone(), &base.join("addons"), &base.join("library"),
        base.join("settings.json"), base.join("cache"), BTreeMap::new(), false,
    ).unwrap();
    let session = |clean: bool, read: bool, prior: bool| {
        let next = launch();
        assert!(!sentinel_path.exists());
        assert_eq!(next.settings().crash_strikes.contains(&skin_sha), prior);
        assert!(!next.settings().quarantined_hashes.contains(&skin_sha));
        next.on_match_found("retry".into());
        assert_eq!(next.process_room_state(&peers, Instant::now() + Duration::from_secs(5)).len(), 1);
        assert!(next.apply_downloaded_peer_mod("atlas", &skin_sha, &skin_vpk).unwrap());
        if read {
            read_skin(&next);
        }
        next.finish_crash_sentinel(clean);
        next.on_match_ended();
        assert_eq!(sentinel_path.exists(), !clean);
    };
    session(true, true, true);
    session(false, false, false);
    session(false, true, false);
    session(false, true, true);
    let engine2 = launch();
    assert!(engine2.settings().quarantined_hashes.contains(&skin_sha));
    assert!(!sentinel_path.exists());
    assert!(engine2.cached_blob_path(&skin_sha).exists());
    engine2.on_match_found("blocked".into());
    assert!(engine2.process_room_state(&peers, Instant::now() + Duration::from_secs(5)).is_empty());
    assert_eq!(engine2.snapshot().match_state.peers[0].status, "Blocked: Crash Quarantine");
    engine2.on_match_ended();

    // --clear-quarantine helper recovers cleanly!
    let cleared = engine2.clear_quarantined_hashes().unwrap();
    assert_eq!(cleared, 1);
    assert!(engine2.settings().quarantined_hashes.is_empty());
    engine2.on_match_found("clean_match".into());
    engine2.process_room_state(&peers, Instant::now() + Duration::from_secs(5));
    engine2.finish_crash_sentinel(true);
    assert!(engine2.apply_downloaded_peer_mod("atlas", &skin_sha, &skin_vpk).unwrap());
    assert!(!sentinel_path.exists(), "a late download must not undo a clean shutdown");

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn agt_h1_h2_m9_console_log_tailer_non_utf8_partial_rotation_and_anti_spoof() {
    // 1. Anti-spoofing and anchoring checks on parse_console_line.
    for spoof in [
        "12/08 10:00:01 [All] TrollPlayer: Lobby 12345 for Match 99999 created",
        "12/08 10:00:01 [Team] TrollPlayer: Lobby 12345 for Match 99999 destroyed",
        "12/08 10:00:01 Say: Loading map \"dl_hideout\"",
        "12/08 10:00:01 TrollPlayer: [Client] Map: \"start\"",
        "12/08 10:00:01 Lobby 0 for Match 0 created",
    ] {
        assert_eq!(
            parse_console_line(spoof),
            None,
            "spoofed or zero-ID console line must be rejected: {spoof}"
        );
    }
    assert_eq!(
        parse_console_line("12/08 17:35:44 [Client] CL:  Connected to '[::1]:27015'"),
        Some(MatchLifecycleEvent::ServerConnected {
            address: "[::1]:27015".into(),
            is_local: true,
        })
    );
    assert_eq!(
        parse_console_line("12/08 17:35:44 [Client] Map: \"dl_hideout\""),
        Some(MatchLifecycleEvent::ReturnedToHideout)
    );

    // 2. Live tailer: non-UTF8 bytes, partial line flush, and inode-based log rotation!
    let base = unique_dir("agt_h1_tailer");
    let log_path = base.join("console.log");
    std::fs::write(&log_path, b"12/08 09:00:00 startup\n").unwrap();

    let (tx, mut rx) = mpsc::unbounded_channel();
    let tailer = spawn_console_tailer(log_path.clone(), tx);
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Append invalid UTF-8 + partial line (no newline yet).
    {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&log_path)
            .unwrap();
        f.write_all(b"\xff\xfe invalid utf8 payload\n").unwrap();
        f.write_all(b"12/08 10:00:01 Lobby 77777").unwrap();
        f.flush().unwrap();
    }
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(rx.try_recv().is_err(), "partial line without newline must wait");

    // Finish the partial line with `\n` -> event must fire!
    {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&log_path)
            .unwrap();
        f.write_all(b" for Match 88888 created\n").unwrap();
        f.flush().unwrap();
    }
    let ev1 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("MatchFound after non-UTF8 + partial flush")
        .unwrap();
    assert_eq!(
        ev1,
        MatchLifecycleEvent::MatchFound {
            lobby_id: "77777".into(),
            match_id: "88888".into(),
        }
    );

    // Replace log file with a LARGER rotated file (tests inode-change detection even when new len > old offset!).
    let rotated_tmp = base.join("console.log.new");
    let mut rotated_content = "0".repeat(512);
    rotated_content.push('\n');
    rotated_content.push_str("12/08 10:05:00 Lobby 77777 for Match 88888 destroyed\n");
    std::fs::write(&rotated_tmp, rotated_content).unwrap();
    std::fs::rename(&rotated_tmp, &log_path).unwrap();

    let ev2 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("MatchEnded after inode-rotated larger console.log")
        .unwrap();
    assert_eq!(
        ev2,
        MatchLifecycleEvent::MatchEnded {
            lobby_id: "77777".into(),
            match_id: "88888".into(),
        }
    );

    tailer.abort();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn agt_h3_hideout_rejoin_preserves_peer_skins_and_next_match_clears_them() {
    let base = unique_dir("agt_h3");
    let stock = build_synthetic_stock(&base);
    let engine = init_engine(
        &base,
        stock,
        GlamourSettings {
            allow_stranger_uploads: true,
            allow_stranger_custom_skins: true,
            allow_stranger_custom_audio: true,
            ..Default::default()
        },
    );

    let _ = engine.on_match_found("m1".into());
    let skin_vpk = build_skin_vpk("atlas", "peer_skin", false);
    let skin_sha = sha256_hex(&skin_vpk);
    let desc = make_descriptor("atlas", &skin_sha, skin_vpk.len() as u64, true, false, "r2", false);
    let _ = engine.process_room_state(
        &[PeerStateWire {
            device_id: "peer_rejoin".into(),
            roster_heroes: vec!["atlas".into()],
            confirmed_hero: Some("atlas".into()),
            mods: BTreeMap::from([("atlas".into(), desc)]),
        }],
        Instant::now() + Duration::from_secs(5),
    );
    assert!(engine.apply_downloaded_peer_mod("atlas", &skin_sha, &skin_vpk).unwrap());
    assert!(
        read_hero_model_rerl_paths(&engine, "atlas")
            .iter()
            .any(|p| p.contains("glamour"))
    );

    // Mid-match visit to Hideout ("Disconnect & Reload Skins -> Rejoin") preserves peer skin!
    engine.on_returned_to_hideout();
    let snap_hideout = engine.snapshot();
    assert!(snap_hideout.match_state.in_match);
    assert_eq!(snap_hideout.match_state.peers.len(), 1);
    assert_eq!(snap_hideout.match_state.peers[0].status, "Loaded");
    assert!(
        read_hero_model_rerl_paths(&engine, "atlas")
            .iter()
            .any(|p| p.contains("glamour")),
        "mid-match Hideout visit must keep downloaded peer skin mounted for Rejoin"
    );

    // Back-to-back Match 2 MUST clear Match 1's peer skin back to vanilla/local!
    let _ = engine.on_match_found("m2".into());
    assert!(
        read_hero_model_rerl_paths(&engine, "atlas")
            .iter()
            .all(|p| !p.contains("glamour")),
        "back-to-back Match 2 must clear Match 1 peer 3D skins"
    );

    engine.clear_crash_sentinel();
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn agt_h7_h8_pan_h3_l6_bridge_security_cors_host_auth_and_ws_errors() {
    let base = unique_dir("agt_h7_h8");
    let stock = build_synthetic_stock(&base);
    let engine = init_engine(&base, stock, GlamourSettings::default());
    engine.set_mount_mode("direct");
    assert!(
        !engine.snapshot().match_state.can_quick_reload_skin,
        "canQuickReloadSkin must be false in DirectMaterialized mode"
    );

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let token = random_session_token();
    let sync = SyncClient::new(Arc::clone(&engine));
    let (addr, handle) = start_bridge_server_on_listener(
        listener,
        Arc::clone(&engine),
        sync,
        token.clone(),
        Some("https://bridge.example/bridge.html"),
        None,
        None,
    )
    .unwrap();

    let http = reqwest::Client::new();

    // 1. Bad Host header (DNS rebinding) -> 403
    let rebind = http
        .get(format!("http://{addr}/api/state?token={token}"))
        .header("host", "evil.attacker.com")
        .send()
        .await
        .unwrap();
    assert_eq!(rebind.status(), StatusCode::FORBIDDEN);

    // 2. Evil Origin -> 403 and NO ACAO: *
    let evil_cors = http
        .get(format!("http://{addr}/api/state?token={token}"))
        .header("origin", "https://evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(evil_cors.status(), StatusCode::FORBIDDEN);
    assert!(evil_cors.headers().get("access-control-allow-origin").is_none());

    // 3. Allowed bridge Origin -> 200 with echoed specific Origin
    let good_cors = http
        .get(format!("http://{addr}/api/state"))
        .header("origin", "https://bridge.example")
        .header("x-glamour-token", &token)
        .send()
        .await
        .unwrap();
    assert_eq!(good_cors.status(), StatusCode::OK);
    assert_eq!(
        good_cors
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("https://bridge.example")
    );

    // 4. Authorization: Bearer <token> accepted
    let bearer_ok = http
        .get(format!("http://{addr}/api/state"))
        .header("authorization", format!("Bearer {token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(bearer_ok.status(), StatusCode::OK);

    // 5. Unauthenticated POST /api/cmd with invalid JSON -> 401 (NOT 422!)
    let unauth_bad_json = http
        .post(format!("http://{addr}/api/cmd"))
        .header("content-type", "application/json")
        .body("{not valid json")
        .send()
        .await
        .unwrap();
    assert_eq!(
        unauth_bad_json.status(),
        StatusCode::UNAUTHORIZED,
        "auth check must run BEFORE JSON body deserialization"
    );

    // 6. FlagMod validation rejects bad reason or non-hex hash -> 400
    let bad_flag = http
        .post(format!("http://{addr}/api/cmd"))
        .header("x-glamour-token", &token)
        .json(&UiCommand::FlagMod {
            slice_sha256: "not-a-sha".into(),
            reason: "spam".into(),
            gb_mod_id: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(bad_flag.status(), StatusCode::BAD_REQUEST);

    // 7. WebSocket invalid JSON command returns cmd_ack ok=false
    let (ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws?token={token}"))
        .await
        .unwrap();
    let (mut w, mut r) = ws.split();
    let _init = tokio::time::timeout(Duration::from_secs(2), r.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    w.send(tokio_tungstenite::tungstenite::Message::Text(
        "{invalid_ws_cmd".into(),
    ))
    .await
    .unwrap();
    let ack_txt = tokio::time::timeout(Duration::from_secs(2), r.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .into_text()
        .unwrap();
    let ack_val: Value = serde_json::from_str(&ack_txt).unwrap();
    assert_eq!(ack_val["type"], "cmd_ack");
    assert_eq!(ack_val["ok"], false);

    handle.abort();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn agt_h10_m1_m3_m5_m6_h12_l1_pan_h8_m6_engine_and_library_invariants() {
    let base = unique_dir("agt_invariants");
    let stock = build_synthetic_stock(&base);
    let addons = base.join("addons");
    let library = base.join("library");
    std::fs::create_dir_all(&addons).unwrap();
    std::fs::create_dir_all(&library).unwrap();

    // AGT-M6: numeric pak sort (pak2 before pak10) + duplicate filename disambiguation across addons/ & library/
    // + asymmetric global pack counts (PAN-H8).
    let skin_atlas = build_skin_vpk("atlas", "skin_a", false);
    let audio_atlas = build_audio_vpk("atlas", 2000, None);
    std::fs::write(addons.join("pak10_dir.vpk"), &skin_atlas).unwrap();
    std::fs::write(addons.join("pak2_dir.vpk"), &audio_atlas).unwrap();
    std::fs::write(library.join("pak2_dir.vpk"), &audio_atlas).unwrap();

    // Build an asymmetric multi-hero pack: 10 heroes with visuals, 2 with audio!
    let mut pack_entries: Vec<(String, Vec<u8>)> = Vec::new();
    for slug in &TEST_HEROES[..10] {
        pack_entries.push((
            format!("models/heroes_staging/{slug}/{slug}.vmdl_c"),
            make_model_bytes(slug, "pack"),
        ));
        pack_entries.push((
            format!("models/heroes_staging/{slug}/materials/{slug}_body.vmat_c"),
            make_material_bytes(slug, "pack", false),
        ));
    }
    for slug in &TEST_HEROES[..2] {
        pack_entries.push((
            format!("sounds/abilities/{slug}/cast.vsnd_c"),
            make_pcm16_vsnd_bytes(1800, None),
        ));
    }
    let pack_refs: Vec<(&str, &[u8])> = pack_entries
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_slice()))
        .collect();
    std::fs::write(library.join("mega_pack.vpk"), build_vpk(&pack_refs)).unwrap();

    // Direct library scan check for numeric ordering and unique IDs.
    let catalog = HeroCatalog::from_stock_vpk(&stock).unwrap();
    let lib = LocalModLibrary::scan(
        &stock,
        &catalog,
        &BTreeMap::new(),
        &addons,
        &library,
        &SafetyPolicy::default(),
    )
    .unwrap();
    let atlas_mods = lib.by_hero.get("atlas").unwrap();
    let ids: std::collections::HashSet<&str> = atlas_mods.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids.len(), atlas_mods.len(), "disambiguated mod IDs must all be unique");
    let pak2_pos = atlas_mods
        .iter()
        .position(|m| m.source_vpk_path.ends_with("addons/pak2_dir.vpk"))
        .unwrap();
    let pak10_pos = atlas_mods
        .iter()
        .position(|m| m.source_vpk_path.ends_with("addons/pak10_dir.vpk"))
        .unwrap();
    assert!(pak2_pos < pak10_pos, "pak2_dir.vpk must sort before pak10_dir.vpk");

    let cfg_path = base.join("settings.json");
    GlamourSettings::default().save(&cfg_path).unwrap();
    let engine = GlamourEngine::initialize(
        DeviceIdentity::generate(),
        Arc::clone(&stock),
        &addons,
        &library,
        cfg_path,
        base.join("cache"),
        BTreeMap::new(),
        false,
    )
    .unwrap();

    // PAN-H8: Global pack emits accurate visualHeroCount=10, audioHeroCount=2!
    let snap = engine.snapshot();
    let mega = snap
        .global_packs
        .iter()
        .find(|p| p.name.contains("Mega"))
        .expect("mega_pack global pack");
    assert_eq!(mega.visual_hero_count, 10);
    assert_eq!(mega.audio_hero_count, 2);

    // AGT-H10: select_local_mod_slot validates unknown mod ID and mismatched slot!
    assert!(
        engine
            .select_local_mod_slot("atlas", Some("does_not_exist".to_string()), Some("skin"))
            .is_err()
    );
    let audio_only_id = snap
        .local_heroes
        .iter()
        .find(|h| h.slug == "atlas")
        .unwrap()
        .installed_mods
        .iter()
        .find(|m| m.has_audio && !m.has_visuals)
        .unwrap()
        .id
        .clone();
    assert!(
        engine
            .select_local_mod_slot("atlas", Some(audio_only_id), Some("skin"))
            .is_err(),
        "audio-only mod must be rejected for skin slot"
    );

    // AGT-H10: When enabled=false, selecting local skin must NOT mount modded skin into bank!
    engine
        .handle_ui_command(UiCommand::UpdateSettings {
            patch: SettingsPatch {
                enabled: Some(false),
                ..Default::default()
            },
        })
        .unwrap();
    let skin_only_id = snap
        .local_heroes
        .iter()
        .find(|h| h.slug == "atlas")
        .unwrap()
        .installed_mods
        .iter()
        .find(|m| m.has_visuals && !m.has_audio)
        .unwrap()
        .id
        .clone();
    engine
        .select_local_mod_slot("atlas", Some(skin_only_id), Some("skin"))
        .unwrap();
    assert!(
        read_hero_model_rerl_paths(&engine, "atlas")
            .iter()
            .all(|p| !p.contains("glamour")),
        "selecting skin while enabled=false must not mount modded assets into bank"
    );

    // AGT-M5 + AGT-M1 + AGT-H12 + PAN-M6:
    // Start a match while disabled, receive peers with multi-byte UTF-8 device_id + confirmed vs speculative!
    let _ = engine.on_match_found("m_combo".into());
    let peer_vpk = build_skin_vpk("nano", "confirmed_win", false);
    let peer_sha = sha256_hex(&peer_vpk);
    let spec_vpk = build_skin_vpk("nano", "spec_lose", false);
    let spec_sha = sha256_hex(&spec_vpk);
    let _ = engine.process_room_state(
        &[
            PeerStateWire {
                device_id: "🔥spec_peer".into(),
                roster_heroes: vec!["nano".into()],
                confirmed_hero: None,
                mods: BTreeMap::from([(
                    "nano".into(),
                    make_descriptor("nano", &spec_sha, spec_vpk.len() as u64, true, false, "r2", false),
                )]),
            },
            PeerStateWire {
                device_id: "⭐confirmed_peer".into(),
                roster_heroes: vec!["nano".into()],
                confirmed_hero: Some("nano".into()),
                mods: BTreeMap::from([(
                    "nano".into(),
                    make_descriptor("nano", &peer_sha, peer_vpk.len() as u64, true, false, "r2", false),
                )]),
            },
        ],
        Instant::now() + Duration::from_secs(5),
    );
    // Flip BOTH enabled=true AND allow_stranger_uploads=true in one patch -> evaluates last_room_peers!
    let effect = engine
        .handle_ui_command(UiCommand::UpdateSettings {
            patch: SettingsPatch {
                enabled: Some(true),
                allow_stranger_uploads: Some(true),
                ..Default::default()
            },
        })
        .unwrap();
    let effects = effect.into_vec();
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, UiCommandEffect::FetchTrustedPeers(list) if list.len() == 1)),
        "enabling Glamour mid-match must re-evaluate last_room_peers immediately: {effects:?}"
    );
    // Confirmed peer MUST win the nano slot over the speculative peer (AGT-M1), and UTF-8 device_id didn't panic (AGT-H12)!
    let match_snap = engine.snapshot();
    let nano_card = match_snap
        .match_state
        .peers
        .iter()
        .find(|p| p.hero_slug == "nano")
        .unwrap();
    assert_eq!(nano_card.peer_id, "⭐confirmed_peer");
    assert!(nano_card.player_name.starts_with("Player "));

    // PAN-M6: ReportRoster with empty / "Unnamed" player_name must preserve "Player ..." fallback!
    engine
        .handle_ui_command(UiCommand::ReportRoster {
            local_hero_slug: Some("atlas".into()),
            players: vec![RosterPlayerReport {
                hero_slug: "nano".into(),
                player_name: "Unnamed".into(),
                is_local: false,
                team: "enemy".into(),
            }],
        })
        .unwrap();
    let after_unnamed = engine.snapshot();
    let nano_after = after_unnamed
        .match_state
        .peers
        .iter()
        .find(|p| p.hero_slug == "nano")
        .unwrap();
    assert!(
        nano_after.player_name.starts_with("Player "),
        "Unnamed roster report must not overwrite Player fallback, got: {}",
        nano_after.player_name
    );

    // AGT-M3: LRU cache cap protects active peer blob & prunes orphaned derived/*.sha256!
    assert!(engine.apply_downloaded_peer_mod("nano", &peer_sha, &peer_vpk).unwrap());
    let derived_dir = base.join("cache/derived");
    std::fs::create_dir_all(&derived_dir).unwrap();
    let orphan_ptr = derived_dir.join("0000000000000000000000000000000000000000000000000000000000000001.sha256");
    std::fs::write(&orphan_ptr, "deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef").unwrap();
    engine.enforce_cache_cap_bytes(1); // Tiny 1-byte cap: active peer blob must survive, orphan derived ptr must be pruned!
    assert!(
        engine.cached_blob_path(&peer_sha).exists(),
        "active peer blob must be protected from LRU cache eviction"
    );
    assert!(
        !orphan_ptr.exists(),
        "orphaned derived/*.sha256 pointer must be pruned during cache eviction"
    );

    // AGT-L1: load_panorama_files_with_bridge rejects evil non-HTTPS bridge URL & safely escapes quotes.
    let pano_dir = base.join("pano");
    std::fs::create_dir_all(pano_dir.join("panorama/scripts")).unwrap();
    let cfg_vrf_bytes = VrfResource {
        header_version: RESOURCE_HEADER_VERSION,
        resource_version: 1,
        blocks: vec![VrfBlock {
            tag: *b"DATA",
            data: b"port: __GLAMOUR_PORT__, token: \"__GLAMOUR_TOKEN__\", bridgeUrl: \"https://glamour.rndaom.com/bridge.html\"".to_vec(),
        }],
        trailing_data: Vec::new(),
    }
    .serialize()
    .unwrap();
    std::fs::write(
        pano_dir.join("panorama/scripts/glamour_config.vjs_c"),
        cfg_vrf_bytes,
    )
    .unwrap();
    let loaded_pano = load_panorama_files_with_bridge(
        &pano_dir,
        41234,
        "tok\"en\\n",
        Some("http://evil.attacker.com/bridge.html"),
    );
    let patched_vrf = VrfResource::parse(
        loaded_pano
            .get("panorama/scripts/glamour_config.vjs_c")
            .unwrap(),
    )
    .unwrap();
    let cfg_js = String::from_utf8(patched_vrf.blocks[0].data.clone()).unwrap();
    assert!(cfg_js.contains("port: 41234"));
    assert!(cfg_js.contains("token: \"tok\\\"en\\\\n\""));
    assert!(
        !cfg_js.contains("evil.attacker.com"),
        "non-HTTPS non-loopback bridge_url must be rejected"
    );

    engine.clear_crash_sentinel();
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn agt_h5_h9_srv_m6_srv_l2_sync_client_clock_skew_multipart_bound_auth_and_4002_close() {
    assert_eq!(sanitize_header_ascii("🔥 Calico — 日本語"), "Calico");
    assert_eq!(sanitize_header_ascii("🔥🔥🔥"), "Mod");

    let base = unique_dir("agt_sync_client");
    let stock = build_synthetic_stock(&base);

    #[derive(Clone)]
    struct MockState {
        put_attempts: Arc<AtomicUsize>,
        part_attempts: Arc<AtomicUsize>,
        ws_connects: Arc<AtomicUsize>,
        verified_bound_sigs: Arc<Mutex<Vec<String>>>,
        server_clock_offset_secs: i64,
    }

    let state = MockState {
        put_attempts: Arc::new(AtomicUsize::new(0)),
        part_attempts: Arc::new(AtomicUsize::new(0)),
        ws_connects: Arc::new(AtomicUsize::new(0)),
        verified_bound_sigs: Arc::new(Mutex::new(Vec::new())),
        server_clock_offset_secs: 600, // Simulate server 10 min ahead to test 401 skew recovery!
    };

    let app = Router::new()
        .route(
            "/v1/slices/{sha}",
            put(
                |State(st): State<MockState>,
                 AxumPath(sha): AxumPath<String>,
                 headers: HeaderMap,
                 _body: Bytes| async move {
                    let n = st.put_attempts.fetch_add(1, Ordering::SeqCst);
                    // Verify X-Glamour-Name is sanitized printable ASCII!
                    let name = headers
                        .get("x-glamour-name")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    assert!(name.is_ascii() && !name.is_empty());

                    let ts: i64 = headers
                        .get("x-glamour-ts")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0);
                    let srv_now = unix_now_secs() as i64 + st.server_clock_offset_secs;
                    if (srv_now - ts).abs() > 120 {
                        let mut resp_headers = HeaderMap::new();
                        resp_headers.insert(
                            "x-glamour-server-time",
                            HeaderValue::from_str(&srv_now.to_string()).unwrap(),
                        );
                        return (StatusCode::UNAUTHORIZED, resp_headers, "clock skew").into_response();
                    }
                    assert!(n >= 1, "second attempt should arrive with corrected clock offset");
                    // Return SRV-L2 server metadata (`nsfw: true`, `source: "gamebanana"`).
                    let payload = json!({
                        "ok": true,
                        "entry": {
                            "sha256": sha,
                            "heroSlug": "atlas",
                            "source": "gamebanana",
                            "nsfw": true,
                            "verifiedSfw": false,
                            "byteSize": 100
                        }
                    });
                    (StatusCode::CREATED, axum::Json(payload)).into_response()
                },
            ),
        )
        .route(
            "/v1/slices/{sha}/multipart/init",
            post(
                |State(st): State<MockState>,
                 AxumPath(sha): AxumPath<String>,
                 headers: HeaderMap,
                 body: Bytes| async move {
                    let pubkey = headers.get("x-glamour-pubkey").unwrap().to_str().unwrap();
                    let ts: u64 = headers
                        .get("x-glamour-ts")
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .parse()
                        .unwrap();
                    let sig = headers.get("x-glamour-sig").unwrap().to_str().unwrap();
                    let body_sha = sha256_hex(&body);
                    let expected_payload = sha256_hex(format!("{sha}:{body_sha}").as_bytes());
                    assert!(
                        DeviceIdentity::verify_signature(
                            pubkey,
                            ts,
                            "multipart_init",
                            &expected_payload,
                            sig
                        ),
                        "multipart_init signature MUST bind expected_sha256:body_sha256"
                    );
                    st.verified_bound_sigs.lock().unwrap().push("init".into());
                    (
                        StatusCode::OK,
                        axum::Json(json!({ "deduplicated": false, "uploadId": "up_123" })),
                    )
                        .into_response()
                },
            ),
        )
        .route(
            "/v1/slices/{sha}/multipart/{upload_id}/part/{part_num}",
            put(
                |State(st): State<MockState>,
                 AxumPath((_sha, _upload_id, part_num)): AxumPath<(String, String, u32)>,
                 _body: Bytes| async move {
                    // Fail first attempt on part 1 with 503 to verify bounded retry succeeds!
                    let attempt = st.part_attempts.fetch_add(1, Ordering::SeqCst);
                    if part_num == 1 && attempt == 0 {
                        return (StatusCode::SERVICE_UNAVAILABLE, "transient").into_response();
                    }
                    (
                        StatusCode::OK,
                        axum::Json(json!({ "partNumber": part_num, "etag": format!("etag_{part_num}") })),
                    )
                        .into_response()
                },
            ),
        )
        .route(
            "/v1/slices/{sha}/multipart/{upload_id}/complete",
            post(
                |State(st): State<MockState>,
                 AxumPath((sha, upload_id)): AxumPath<(String, String)>,
                 headers: HeaderMap,
                 body: Bytes| async move {
                    let pubkey = headers.get("x-glamour-pubkey").unwrap().to_str().unwrap();
                    let ts: u64 = headers
                        .get("x-glamour-ts")
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .parse()
                        .unwrap();
                    let sig = headers.get("x-glamour-sig").unwrap().to_str().unwrap();
                    let body_sha = sha256_hex(&body);
                    let expected_payload =
                        sha256_hex(format!("{sha}:{upload_id}:{body_sha}").as_bytes());
                    assert!(
                        DeviceIdentity::verify_signature(
                            pubkey,
                            ts,
                            "multipart_complete",
                            &expected_payload,
                            sig
                        ),
                        "multipart_complete signature MUST bind sha:upload_id:body_sha"
                    );
                    st.verified_bound_sigs.lock().unwrap().push("complete".into());
                    (StatusCode::CREATED, axum::Json(json!({ "ok": true }))).into_response()
                },
            ),
        )
        .route(
            "/v1/match/{room_key}/ws",
            get(|State(st): State<MockState>, ws: WebSocketUpgrade| async move {
                st.ws_connects.fetch_add(1, Ordering::SeqCst);
                ws.on_upgrade(|mut socket: WebSocket| async move {
                    let _ = socket.recv().await;
                    let _ = socket
                        .send(AxumWsMsg::Close(Some(CloseFrame {
                            code: 4002,
                            reason: "Replaced by newer connection".into(),
                        })))
                        .await;
                })
            }),
        )
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv_url = format!("http://{addr}");
    let srv_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let engine = init_engine(
        &base,
        stock,
        GlamourSettings {
            server_url: srv_url.clone(),
            ..Default::default()
        },
    );
    let client = SyncClient::new(Arc::clone(&engine));

    // 1. Single PUT: tests Unicode display name sanitization + 401 X-Glamour-Server-Time clock-skew
    //    auto-healing + SRV-L2 server metadata preservation!
    let data = b"synthetic-slice-bytes";
    let sha = sha256_hex(data);
    let resp = client
        .upload_slice_with_meta(&srv_url, &sha, data, "atlas", "🔥 Calico — 日本語", true, false)
        .await
        .expect("single PUT must self-heal after 401 clock skew")
        .expect("server returned entry metadata");
    assert_eq!(state.put_attempts.load(Ordering::SeqCst), 2);
    assert_eq!(resp.source, "gamebanana");
    assert!(resp.nsfw);

    // 2. Multipart upload: tests bound init/complete signatures + transient 503 part retry!
    let mp_data = vec![0x5Au8; 64];
    let mp_sha = sha256_hex(&mp_data);
    let mp_ok = client
        .upload_slice_multipart(
            &srv_url,
            &mp_sha,
            &mp_data,
            32,
            "atlas",
            "🔥 Multipart",
            true,
            false,
            false,
        )
        .await;
    assert!(mp_ok, "multipart upload must succeed with bound auth & 503 retry");
    assert_eq!(
        *state.verified_bound_sigs.lock().unwrap(),
        vec!["init".to_string(), "complete".to_string()]
    );
    assert!(state.part_attempts.load(Ordering::SeqCst) >= 3);

    // 3. WS close 4002 terminates run_match_session cleanly without reconnecting!
    let (_cancel_tx, cancel_rx) = mpsc::channel(1);
    tokio::time::timeout(
        Duration::from_secs(3),
        client.run_match_session("room4002".into(), Duration::from_secs(2), cancel_rx),
    )
    .await
    .expect("run_match_session must exit promptly on WS close code 4002");
    assert_eq!(
        state.ws_connects.load(Ordering::SeqCst),
        1,
        "WS close code 4002 must stop reconnect loop immediately"
    );

    srv_handle.abort();
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn sync_upload_supersede_cancel_concurrency_cap_and_repeat_dedup() {
    let base = unique_dir("sync_upload_fix");
    let stock = build_synthetic_stock(&base);
    let addons = base.join("addons");
    let library = base.join("library");
    std::fs::create_dir_all(&addons).unwrap();
    std::fs::create_dir_all(&library).unwrap();

    // Dual-slot mod for drifter (both visuals and audio) to reproduce skin-only -> skin+audio supersede.
    let drifter_model = make_model_bytes("drifter", "freddy");
    let drifter_mat = make_material_bytes("drifter", "freddy", false);
    let drifter_vsnd = make_pcm16_vsnd_bytes(2400, None);
    let drifter_vpk = build_vpk(&[
        ("models/heroes_staging/drifter/drifter.vmdl_c", &drifter_model),
        (
            "models/heroes_staging/drifter/materials/drifter_body.vmat_c",
            &drifter_mat,
        ),
        ("sounds/abilities/drifter/cast.vsnd_c", &drifter_vsnd),
    ]);
    std::fs::write(addons.join("pak01_dir.vpk"), &drifter_vpk).unwrap();

    // Two 6-hero audio packs in library/ to test global upload concurrency cap, repeat dedup,
    // and mid-batch pack-disable cancellation.
    let pack_heroes = &TEST_HEROES[..6];
    let build_six_pack = |amp: i16| -> Vec<u8> {
        let owned: Vec<(String, Vec<u8>)> = pack_heroes
            .iter()
            .map(|slug| {
                (
                    format!("sounds/abilities/{slug}/cast.vsnd_c"),
                    make_pcm16_vsnd_bytes(amp, None),
                )
            })
            .collect();
        let refs: Vec<(&str, &[u8])> = owned
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_slice()))
            .collect();
        build_vpk(&refs)
    };
    std::fs::write(library.join("six_pack_v1.vpk"), build_six_pack(1500)).unwrap();
    std::fs::write(library.join("six_pack_v2.vpk"), build_six_pack(2900)).unwrap();

    #[derive(Clone)]
    struct UploadMockState {
        resolve_calls: Arc<AtomicUsize>,
        put_calls: Arc<AtomicUsize>,
        active_puts: Arc<AtomicUsize>,
        peak_active_puts: Arc<AtomicUsize>,
        slow_skin_only_started: Arc<Notify>,
        slow_pack_mode: Arc<AtomicBool>,
        slow_pack_started: Arc<Notify>,
    }

    let mock_state = UploadMockState {
        resolve_calls: Arc::new(AtomicUsize::new(0)),
        put_calls: Arc::new(AtomicUsize::new(0)),
        active_puts: Arc::new(AtomicUsize::new(0)),
        peak_active_puts: Arc::new(AtomicUsize::new(0)),
        slow_skin_only_started: Arc::new(Notify::new()),
        slow_pack_mode: Arc::new(AtomicBool::new(false)),
        slow_pack_started: Arc::new(Notify::new()),
    };

    let app = Router::new()
        .route(
            "/v1/resolve-hash",
            post(|State(st): State<UploadMockState>| async move {
                st.resolve_calls.fetch_add(1, Ordering::SeqCst);
                (StatusCode::OK, axum::Json(json!({ "found": false }))).into_response()
            }),
        )
        .route(
            "/v1/slices/{sha}",
            put(
                |State(st): State<UploadMockState>,
                 AxumPath(sha): AxumPath<String>,
                 headers: HeaderMap,
                 body: Bytes| async move {
                    st.put_calls.fetch_add(1, Ordering::SeqCst);
                    let cur = st.active_puts.fetch_add(1, Ordering::SeqCst) + 1;
                    st.peak_active_puts.fetch_max(cur, Ordering::SeqCst);

                    struct DecOnDrop(Arc<AtomicUsize>);
                    impl Drop for DecOnDrop {
                        fn drop(&mut self) {
                            self.0.fetch_sub(1, Ordering::SeqCst);
                        }
                    }
                    let _dec = DecOnDrop(Arc::clone(&st.active_puts));

                    let hero = headers
                        .get("x-glamour-hero")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let has_audio = headers
                        .get("x-glamour-has-audio")
                        .and_then(|v| v.to_str().ok())
                        == Some("true");
                    let has_visuals = headers
                        .get("x-glamour-has-visuals")
                        .and_then(|v| v.to_str().ok())
                        == Some("true");

                    if hero == "drifter" && has_visuals && !has_audio {
                        st.slow_skin_only_started.notify_one();
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    } else if st.slow_pack_mode.load(Ordering::Acquire) {
                        st.slow_pack_started.notify_one();
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    } else {
                        tokio::time::sleep(Duration::from_millis(60)).await;
                    }

                    (
                        StatusCode::CREATED,
                        axum::Json(json!({
                            "deduplicated": false,
                            "entry": {
                                "sha256": sha,
                                "source": "r2",
                                "downloadUrl": format!("/v1/slices/{sha}"),
                                "heroSlug": hero,
                                "byteSize": body.len(),
                                "hasVisuals": has_visuals,
                                "hasAudio": has_audio,
                                "nsfw": false,
                                "verifiedSfw": false,
                                "blocked": false
                            }
                        })),
                    )
                        .into_response()
                },
            ),
        )
        .with_state(mock_state.clone());

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv_url = format!("http://{addr}");
    let srv_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // Start with ONLY drifter skin active (audio explicitly vanilla), and all 6 pack heroes vanilla.
    let mut settings = GlamourSettings {
        server_url: srv_url.clone(),
        ..Default::default()
    };
    settings.local_selected_audio.insert("drifter".into(), None);
    for slug in pack_heroes {
        settings.local_selected_skin.insert((*slug).into(), None);
        settings.local_selected_audio.insert((*slug).into(), None);
    }
    let engine = init_engine(&base, stock, settings);
    let client = SyncClient::new(Arc::clone(&engine));

    let drifter_mod_id = engine
        .snapshot()
        .local_heroes
        .into_iter()
        .find(|h| h.slug == "drifter")
        .unwrap()
        .installed_mods[0]
        .id
        .clone();

    // 1. Start skin-only upload for drifter (which stalls 5s on mock server), then immediately
    //    enable drifter's audio slot too -> old upload MUST cancel immediately!
    let c_old = client.clone();
    let old_task = tokio::spawn(async move {
        c_old.sync_hero_loadout("drifter").await;
    });
    tokio::time::timeout(
        Duration::from_secs(2),
        mock_state.slow_skin_only_started.notified(),
    )
    .await
    .expect("drifter skin-only PUT should reach mock server");

    engine
        .select_local_mod_slot("drifter", Some(drifter_mod_id), Some("audio"))
        .unwrap();
    let t_supersede = Instant::now();
    client.sync_hero_loadout("drifter").await;
    tokio::time::timeout(Duration::from_secs(2), old_task)
        .await
        .expect("superseded drifter skin-only upload must cancel immediately instead of waiting 5s")
        .unwrap();
    assert!(
        t_supersede.elapsed() < Duration::from_secs(2),
        "replacement upload + cancellation should complete rapidly, took {:?}",
        t_supersede.elapsed()
    );

    let (_, published_after_drifter) = engine.shareable_local_mods();
    let drifter_desc = published_after_drifter
        .get("drifter")
        .expect("drifter combined skin+audio slice must be published");
    assert!(drifter_desc.has_visuals && drifter_desc.has_audio);
    assert!(
        engine.snapshot().sync_progress.is_none(),
        "sync_progress must clear after superseded single-hero sync finishes"
    );

    // 2. Enable 6-hero pack v1 -> batch sync must enforce global upload concurrency <= 2!
    let snap = engine.snapshot();
    let pack_v1_id = snap
        .global_packs
        .iter()
        .find(|p| p.name.contains("V1"))
        .expect("six_pack_v1 global pack")
        .pack_id
        .clone();
    let pack_v2_id = snap
        .global_packs
        .iter()
        .find(|p| p.name.contains("V2"))
        .expect("six_pack_v2 global pack")
        .pack_id
        .clone();

    engine.select_global_pack(&pack_v1_id, true, None).unwrap();
    mock_state.peak_active_puts.store(0, Ordering::SeqCst);
    client.sync_local_loadout_to_registry().await;

    let (_, published_v1) = engine.shareable_local_mods();
    assert_eq!(
        published_v1.len(),
        7,
        "drifter + all 6 pack_v1 heroes must be published"
    );
    assert!(
        mock_state.peak_active_puts.load(Ordering::SeqCst) <= 2,
        "global upload concurrency must stay <= 2, saw {}",
        mock_state.peak_active_puts.load(Ordering::SeqCst)
    );
    assert!(engine.snapshot().sync_progress.is_none());

    // 3. Repeat sync with unchanged loadouts -> 0 redundant network calls!
    let resolves_before = mock_state.resolve_calls.load(Ordering::SeqCst);
    let puts_before = mock_state.put_calls.load(Ordering::SeqCst);
    client.sync_local_loadout_to_registry().await;
    assert_eq!(
        mock_state.resolve_calls.load(Ordering::SeqCst),
        resolves_before,
        "already-published loadouts must skip redundant /v1/resolve-hash calls"
    );
    assert_eq!(
        mock_state.put_calls.load(Ordering::SeqCst),
        puts_before,
        "already-published loadouts must skip redundant PUT uploads"
    );

    // 4. Enable 6-hero pack v2 (5s slow mock PUTs), then immediately disable pack v2 mid-batch
    //    (like turning off Ed, Edd n Eddy mid-sync!) -> old batch cancels immediately!
    engine.select_local_mod("drifter", None).unwrap();
    engine.select_global_pack(&pack_v1_id, false, None).unwrap();
    engine.select_global_pack(&pack_v2_id, true, None).unwrap();
    mock_state.slow_pack_mode.store(true, Ordering::Release);

    let c_batch = client.clone();
    let batch_task = tokio::spawn(async move {
        c_batch.sync_local_loadout_to_registry().await;
    });
    tokio::time::timeout(
        Duration::from_secs(2),
        mock_state.slow_pack_started.notified(),
    )
    .await
    .expect("pack v2 batch should start uploading");

    engine.select_global_pack(&pack_v2_id, false, None).unwrap();
    let t_cancel = Instant::now();
    client.sync_local_loadout_to_registry().await;
    tokio::time::timeout(Duration::from_secs(2), batch_task)
        .await
        .expect("superseded batch sync must cancel immediately instead of waiting for 5s PUTs")
        .unwrap();
    assert!(
        t_cancel.elapsed() < Duration::from_secs(2),
        "disabling pack mid-batch must cancel in-flight uploads rapidly, took {:?}",
        t_cancel.elapsed()
    );
    assert!(
        engine.snapshot().sync_progress.is_none(),
        "sync_progress must remain cleared after disabling pack mid-batch"
    );

    srv_handle.abort();
    let _ = std::fs::remove_dir_all(&base);
}

fn open_peer_settings() -> GlamourSettings {
    GlamourSettings {
        allow_stranger_uploads: true,
        allow_stranger_custom_skins: true,
        allow_stranger_custom_audio: true,
        ..Default::default()
    }
}

fn build_skin_and_audio_vpk(slug: &str, variant: &str, amplitude: i16) -> Vec<u8> {
    let model = make_model_bytes(slug, variant);
    let mat = make_material_bytes(slug, variant, false);
    let vsnd = make_pcm16_vsnd_bytes(amplitude, None);
    let model_p = format!("models/heroes_staging/{slug}/{slug}.vmdl_c");
    let mat_p = format!("models/heroes_staging/{slug}/materials/{slug}_body.vmat_c");
    let snd_p = format!("sounds/abilities/{slug}/cast.vsnd_c");
    build_vpk(&[(&model_p, &model), (&mat_p, &mat), (&snd_p, &vsnd)])
}

fn single_peer(slug: &str, desc: HeroModDescriptor) -> [PeerStateWire; 1] {
    [PeerStateWire {
        device_id: format!("peer_{slug}"),
        roster_heroes: vec![slug.into()],
        confirmed_hero: Some(slug.into()),
        mods: BTreeMap::from([(slug.into(), desc)]),
    }]
}

fn dump_hero_slots(engine: &GlamourEngine, slug: &str) -> Vec<Vec<u8>> {
    let (chunk_idx, chunk) = engine
        .bank
        .chunks
        .iter()
        .enumerate()
        .find(|(_, c)| c.slug == slug)
        .unwrap();
    chunk
        .slots
        .iter()
        .map(|slot| engine.bank.read_logical_slot(chunk_idx, slot, slot.logical_capacity()))
        .collect()
}

#[test]
fn visual_read_between_mount_stages_is_attributed_after_crash() {
    let base = unique_dir("stage_read");
    let stock = build_synthetic_stock(&base);
    // Audio is prepared but not allowed, so the second stage mounts the visuals again.
    let engine = init_engine(
        &base,
        stock,
        GlamourSettings { allow_stranger_custom_audio: false, ..open_peer_settings() },
    );
    let _ = engine.on_match_found("stage_read".into());
    let vpk = build_skin_and_audio_vpk("atlas", "staged", 3000);
    let sha = sha256_hex(&vpk);
    let desc = make_descriptor("atlas", &sha, vpk.len() as u64, true, true, "r2", false);
    let peers = single_peer("atlas", desc);
    let _ = engine.process_room_state(&peers, Instant::now() + Duration::from_secs(5));

    std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if engine
                    .bank
                    .active_hero_state("atlas")
                    .is_some_and(|state| state.label.starts_with("peer:"))
                {
                    let path = "models/heroes_staging/atlas/atlas.vmdl_c";
                    let (idx, slot) = engine.bank.locate_slot("atlas", path).unwrap();
                    return engine.bank.read_logical_slot(idx, slot, 32).len() == 32;
                }
                std::hint::spin_loop();
            }
            false
        });
        assert!(engine.apply_downloaded_peer_mod("atlas", &sha, &vpk).unwrap());
        assert!(reader.join().unwrap(), "the root model must be read once the visuals are mounted");
    });
    assert_eq!(engine.snapshot().match_state.peers[0].status, "Loaded");

    engine.finish_crash_sentinel(false);
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(base.join("cache/active_peers.json")).unwrap()).unwrap();
    let read_hashes: Vec<&str> = record["read_hashes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|h| h.as_str())
        .collect();
    assert_eq!(read_hashes, [sha.as_str()], "a read between the two mount stages must be attributed");

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn unsafe_audio_after_visual_mount_is_reported_as_partial() {
    let base = unique_dir("audio_stage_fail");
    let stock = build_synthetic_stock(&base);
    let engine = init_engine(&base, stock, open_peer_settings());
    let _ = engine.on_match_found("audio_stage_fail".into());
    // Full-scale square wave: the visuals pass, the sound exceeds the loudness cap.
    let vpk = build_skin_and_audio_vpk("atlas", "loud", i16::MAX);
    let sha = sha256_hex(&vpk);
    let desc = make_descriptor("atlas", &sha, vpk.len() as u64, true, true, "r2", false);
    let peers = single_peer("atlas", desc);
    assert_eq!(engine.process_room_state(&peers, Instant::now() + Duration::from_secs(5)).len(), 1);
    assert!(engine.apply_downloaded_peer_mod("atlas", &sha, &vpk).unwrap());

    let card = engine.snapshot().match_state.peers[0].clone();
    assert_eq!(card.status, "Loaded (partial)");
    assert_eq!(card.audio_status.as_deref(), Some("Blocked: Safety"));
    assert!(
        read_hero_model_rerl_paths(&engine, "atlas").iter().any(|p| p.contains("glamour")),
        "validated visuals stay mounted"
    );
    assert!(
        engine.bank.active_hero_state("atlas").unwrap().files.keys().all(|p| !p.starts_with("sounds/")),
        "audio that failed validation must not be mounted"
    );
    assert!(!engine.cached_blob_path(&sha).exists(), "a slice that failed validation must not be cached");
    let sentinel = std::fs::read_to_string(base.join("cache/active_peers.json")).unwrap();
    assert!(sentinel.contains(&sha), "mounted visuals must be listed for crash attribution");

    // A repeated room broadcast keeps the outcome and does not queue the slice again.
    assert!(engine.process_room_state(&peers, Instant::now() + Duration::from_secs(5)).is_empty());
    let card = engine.snapshot().match_state.peers[0].clone();
    assert_eq!(card.status, "Loaded (partial)");
    assert_eq!(card.audio_status.as_deref(), Some("Blocked: Safety"));

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn prepared_cache_entry_is_bound_to_signature_key_build_and_stock() {
    let base = unique_dir("prepared_bind");
    let stock = build_synthetic_stock(&base);
    let identity = DeviceIdentity::generate();
    let launch = |dir: &Path, stock: &Arc<VpkArchive>| {
        for sub in ["addons", "library", "cache"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        open_peer_settings().save(&dir.join("settings.json")).unwrap();
        GlamourEngine::initialize(
            identity.clone(),
            Arc::clone(stock),
            &dir.join("addons"),
            &dir.join("library"),
            dir.join("settings.json"),
            dir.join("cache"),
            BTreeMap::new(),
            false,
        )
        .unwrap()
    };
    let vpk = build_skin_and_audio_vpk("atlas", "prepared", 3000);
    let sha = sha256_hex(&vpk);
    let desc = make_descriptor("atlas", &sha, vpk.len() as u64, true, true, "r2", false);
    let peers = single_peer("atlas", desc);
    let mount = |engine: &GlamourEngine| {
        let _ = engine.on_match_found("prepared".into());
        let _ = engine.process_room_state(&peers, Instant::now() + Duration::from_secs(5));
        assert!(engine.apply_downloaded_peer_mod("atlas", &sha, &vpk).unwrap());
        assert_eq!(engine.snapshot().match_state.peers[0].status, "Loaded");
        dump_hero_slots(engine, "atlas")
    };
    let blobs = base.join("cache/blobs");
    let prepared_files = || -> Vec<PathBuf> {
        std::fs::read_dir(&blobs)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|ext| ext == "prepared"))
            .collect()
    };
    let wait_for = |what: &str, done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };

    let first = launch(&base, &stock);
    let reference = mount(&first);
    wait_for("the prepared entry", &|| prepared_files().len() == 1);
    drop(first);
    let entry_path = prepared_files().remove(0);
    let key = entry_path.file_name().unwrap().to_str().unwrap().to_string();
    let genuine = std::fs::read(&entry_path).unwrap();
    let wait_for_rewrite =
        || wait_for("the entry to be rewritten", &|| std::fs::read(&entry_path).is_ok_and(|b| b == genuine));

    // An entry with altered content, signed by this device for `name`.
    let signed_for = |name: &str| {
        let mut body = genuine[128..].to_vec();
        *body.last_mut().unwrap() ^= 0xff;
        let (_, sig) = identity.sign_request_at(0, name, &sha256_hex(&body));
        [sig.as_bytes(), &body[..]].concat()
    };

    // Control: this device's own signature under the current key is the only accepted form,
    // and altered content shows up in the mounted slots.
    std::fs::write(&entry_path, signed_for(&key)).unwrap();
    assert_ne!(mount(&launch(&base, &stock)), reference, "a matching signed entry must be used");

    // Altered content under the original signature.
    let mut tampered = genuine.clone();
    *tampered.last_mut().unwrap() ^= 0xff;
    std::fs::write(&entry_path, &tampered).unwrap();
    assert_eq!(mount(&launch(&base, &stock)), reference, "tampered entry must not be mounted");
    wait_for_rewrite();

    for cut in [genuine.len() - 7, 64] {
        std::fs::write(&entry_path, &genuine[..cut]).unwrap();
        assert_eq!(mount(&launch(&base, &stock)), reference, "truncated entry must not be mounted");
        wait_for_rewrite();
    }

    // A validly signed entry moved from another key.
    let stock_mtime = std::fs::metadata(base.join("pak01_dir.vpk")).unwrap().modified().unwrap();
    let stock_nanos = stock_mtime.duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let layout = glamour_vrf::remap::BANK_LAYOUT_VERSION;
    let other_key = format!("v{layout}-{stock_nanos}-{sha}-atlas-1.prepared");
    assert_ne!(other_key, key, "the key must cover more than layout version and stock mtime");
    std::fs::write(&entry_path, signed_for(&other_key)).unwrap();
    assert_eq!(mount(&launch(&base, &stock)), reference, "an entry signed for another key must not be mounted");
    wait_for_rewrite();

    // An entry keyed only by layout version and stock mtime is never looked up.
    std::fs::remove_file(&entry_path).unwrap();
    std::fs::write(blobs.join(&other_key), signed_for(&other_key)).unwrap();
    assert_eq!(mount(&launch(&base, &stock)), reference, "an entry from another build must not be mounted");
    wait_for_rewrite();
    std::fs::remove_file(blobs.join(&other_key)).unwrap();

    // Another game build: different stock content behind the same mtime.
    let other_dir = base.join("other_build");
    std::fs::create_dir_all(&other_dir).unwrap();
    let mut files: Vec<(String, Vec<u8>)> = stock
        .entries
        .keys()
        .map(|path| (path.clone(), stock.read_entry(path).unwrap()))
        .collect();
    files.push(("scripts/build_marker.txt".into(), b"other build".to_vec()));
    let refs: Vec<(&str, &[u8])> = files.iter().map(|(k, v)| (k.as_str(), v.as_slice())).collect();
    let other_vpk = other_dir.join("pak01_dir.vpk");
    std::fs::write(&other_vpk, build_vpk(&refs)).unwrap();
    std::fs::File::options().write(true).open(&other_vpk).unwrap().set_modified(stock_mtime).unwrap();
    let other_stock = Arc::new(VpkArchive::open(other_vpk).unwrap());
    let other_reference = mount(&launch(&other_dir, &other_stock));
    std::fs::write(&entry_path, signed_for(&key)).unwrap();
    assert_eq!(
        mount(&launch(&base, &other_stock)),
        other_reference,
        "an entry prepared against another game build must not be mounted"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn stale_prepared_temp_files_are_removed_at_start() {
    let base = unique_dir("prepared_sweep");
    let stock = build_synthetic_stock(&base);
    let blobs = base.join("cache/blobs");
    std::fs::create_dir_all(&blobs).unwrap();
    let stale = blobs.join(format!("v2-0011223344556677-{}-atlas-1.tmp.{}.7", "ab".repeat(32), u32::MAX));
    let own = blobs.join(format!("v2-0011223344556677-{}-atlas-1.tmp.{}.7", "ab".repeat(32), std::process::id()));
    let entry = blobs.join(format!("v2-0011223344556677-{}-atlas-1.prepared", "ab".repeat(32)));
    let blob_tmp = blobs.join(format!("{}.vpk.tmp.{}.7", "cd".repeat(32), u32::MAX));
    for path in [&stale, &own, &entry, &blob_tmp] {
        std::fs::write(path, b"x").unwrap();
    }
    let _engine = init_engine(&base, stock, GlamourSettings::default());
    assert!(!stale.exists(), "a temp file left by another process must be removed");
    assert!(own.exists(), "a temp file of this process may still be in use");
    assert!(entry.exists());
    assert!(blob_tmp.exists(), "only prepared temp files are swept");

    let _ = std::fs::remove_dir_all(&base);
}
