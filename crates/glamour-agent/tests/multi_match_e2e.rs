//! Deterministic multi-match, reconnect, asymmetric-peer, live settings, and broad-pack E2E suite.
//!
//! Uses 100% synthetic stock VPK + hero mod VPK fixtures (no proprietary Steam/Deadlock files
//! required), so every test executes offline and in GitHub Actions CI.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, State};
use axum::response::IntoResponse;
use axum::routing::{get, post, put};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use glamour_agent::config::{
    AudioLayerDescriptor, GlamourSettings, HeroModDescriptor, PeerStateWire, RosterPlayerReport,
    SettingsPatch, UiCommand,
};
use glamour_agent::engine::{GlamourEngine, UiCommandEffect};
use glamour_agent::identity::{DeviceIdentity, sha256_hex};
use glamour_agent::sync_client::SyncClient;
use glamour_vrf::hash::resource_id_hash;
use glamour_vrf::kv3_ast::{Kv3Document, Kv3Node, Kv3Value};
use glamour_vrf::sound_switch::EIGHT_TRACK_SOUNDSTACK_PATH;
use glamour_vrf::vpk::{VPK_INLINE_ARCHIVE, VpkArchive, VpkDirSpec, build_vpk_v2_dir, crc32};
use glamour_vrf::vrf::{
    RESOURCE_HEADER_VERSION, RerEntry, VrfBlock, VrfResource, serialize_rerl,
};
use tokio::sync::mpsc;

/// Twelve synthetic Deadlock hero slugs (>= 10 so broad universal pack rules trigger).
const TEST_HEROES: &[&str] = &[
    "atlas", "nano", "chrono", "inferno", "forge", "ghost", "haze", "bebop", "warden", "drifter",
    "viper", "mirage",
];

fn unique_temp_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(1);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "glamour_multi_match_{tag}_{}_{n}",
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
    .expect("serialize synthetic KV3")
}

fn build_vpk_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut specs = Vec::with_capacity(entries.len());
    let mut inline_data = Vec::new();
    for (path, bytes) in entries {
        specs.push(VpkDirSpec {
            path: (*path).to_string(),
            crc32: crc32(bytes),
            archive_index: VPK_INLINE_ARCHIVE,
            entry_offset: inline_data.len() as u32,
            entry_length: bytes.len() as u32,
        });
        inline_data.extend_from_slice(bytes);
    }
    build_vpk_v2_dir(&specs, &inline_data).expect("build synthetic VPK")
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
    .expect("serialize soundstack VRF")
}

fn make_heroes_vdata_bytes(slugs: &[&str]) -> Vec<u8> {
    let mut entries = Vec::with_capacity(slugs.len());
    for (idx, slug) in slugs.iter().enumerate() {
        let hero_id = (idx + 1) as i32;
        entries.push((
            format!("hero_{slug}"),
            Kv3Node::object(vec![
                (
                    "m_HeroID".into(),
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::Int32(hero_id),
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
    .expect("serialize heroes.vdata_c")
}

fn make_model_bytes(slug: &str, variant: &str) -> Vec<u8> {
    let mat_logical = format!("models/heroes_staging/{slug}/materials/{slug}_body.vmat");
    let rerl = serialize_rerl(&[RerEntry {
        resource_id: resource_id_hash(&mat_logical),
        path: mat_logical.clone(),
        flags: 0,
    }])
    .expect("serialize model RERL");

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
    .expect("serialize model VRF")
}

fn make_material_bytes(slug: &str, variant: &str) -> Vec<u8> {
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
                        value: Kv3Value::Int32(0),
                    },
                ),
            ])]),
        ),
        (
            "m_floatParams".into(),
            Kv3Node::array(vec![Kv3Node::object(vec![
                ("m_name".into(), Kv3Node::string("g_flOpacityScale1")),
                ("m_flValue".into(), Kv3Node::double(1.0)),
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
    .expect("serialize material VRF")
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
    .expect("serialize soundevent VRF")
}

fn make_pcm16_vsnd_bytes(amplitude: i16) -> Vec<u8> {
    let sample_rate: u32 = 22050;
    let sample_count: u32 = 2205; // 0.1s mono PCM16
    let mut pcm = Vec::with_capacity((sample_count as usize) * 2);
    for i in 0..sample_count {
        let sample = if i % 2 == 0 { amplitude } else { -amplitude };
        pcm.extend_from_slice(&sample.to_le_bytes());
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
                        value: Kv3Value::UInt32(pcm.len() as u32),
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
    .expect("serialize vsnd VRF")
}

/// Builds a self-contained synthetic stock `pak01_dir.vpk` with all 12 test heroes.
fn build_synthetic_stock_vpk(dir: &Path) -> Arc<VpkArchive> {
    build_synthetic_stock_with_sounds(dir, &[])
}

fn build_synthetic_stock_with_sounds(dir: &Path, sounds: &[&str]) -> Arc<VpkArchive> {
    build_synthetic_stock(dir, make_soundstack_bytes(), sounds)
}

fn build_synthetic_stock(dir: &Path, soundstack: Vec<u8>, sounds: &[&str]) -> Arc<VpkArchive> {
    let mut owned_entries: Vec<(String, Vec<u8>)> = Vec::new();
    owned_entries.push((
        "scripts/heroes.vdata_c".into(),
        make_heroes_vdata_bytes(TEST_HEROES),
    ));
    owned_entries.push((
        EIGHT_TRACK_SOUNDSTACK_PATH.into(),
        soundstack,
    ));

    let stock_sound = make_pcm16_vsnd_bytes(800);
    for path in sounds {
        owned_entries.push((path.to_string(), stock_sound.clone()));
    }
    for slug in TEST_HEROES {
        owned_entries.push((
            format!("models/heroes_staging/{slug}/{slug}.vmdl_c"),
            make_model_bytes(slug, "stock"),
        ));
        owned_entries.push((
            format!("models/heroes_staging/{slug}/materials/{slug}_body.vmat_c"),
            make_material_bytes(slug, "stock"),
        ));
        owned_entries.push((
            format!("soundevents/hero/{slug}.vsndevts_c"),
            make_soundevent_bytes(slug),
        ));
        owned_entries.push((
            format!("sounds/abilities/{slug}/cast.vsnd_c"),
            stock_sound.clone(),
        ));
    }

    let refs: Vec<(&str, &[u8])> = owned_entries
        .iter()
        .map(|(p, b)| (p.as_str(), b.as_slice()))
        .collect();
    let vpk_bytes = build_vpk_bytes(&refs);
    let stock_path = dir.join("pak01_dir.vpk");
    std::fs::write(&stock_path, &vpk_bytes).unwrap();
    Arc::new(VpkArchive::open(stock_path).unwrap())
}

fn build_hero_skin_vpk_bytes(slug: &str, variant: &str) -> Vec<u8> {
    let mdl_path = format!("models/heroes_staging/{slug}/{slug}.vmdl_c");
    let mat_path = format!("models/heroes_staging/{slug}/materials/{slug}_body.vmat_c");
    let mdl = make_model_bytes(slug, variant);
    let mat = make_material_bytes(slug, variant);
    build_vpk_bytes(&[(&mdl_path, &mdl), (&mat_path, &mat)])
}

fn build_hero_audio_vpk_bytes(slug: &str, amplitude: i16) -> (Vec<u8>, Vec<u8>) {
    let snd_path = format!("sounds/abilities/{slug}/cast.vsnd_c");
    let snd = make_pcm16_vsnd_bytes(amplitude);
    let vpk = build_vpk_bytes(&[(&snd_path, &snd)]);
    (vpk, snd)
}

fn build_broad_skin_pack_vpk_bytes(slugs: &[&str], variant: &str) -> Vec<u8> {
    let mut owned: Vec<(String, Vec<u8>)> = Vec::with_capacity(slugs.len() * 2);
    for slug in slugs {
        owned.push((
            format!("models/heroes_staging/{slug}/{slug}.vmdl_c"),
            make_model_bytes(slug, variant),
        ));
        owned.push((
            format!("models/heroes_staging/{slug}/materials/{slug}_body.vmat_c"),
            make_material_bytes(slug, variant),
        ));
    }
    let refs: Vec<(&str, &[u8])> = owned
        .iter()
        .map(|(p, b)| (p.as_str(), b.as_slice()))
        .collect();
    build_vpk_bytes(&refs)
}

fn read_bank_slot_bytes(engine: &GlamourEngine, slug: &str, slot_path: &str, len: usize) -> Vec<u8> {
    let (chunk_idx, slot) = engine.bank.locate_slot(slug, slot_path)
        .expect("expected virtual slot in hero chunk");
    engine.bank.read_logical_slot(chunk_idx, slot, len)
}

fn make_descriptor(
    hero_slug: &str,
    slice_sha256: String,
    source: &str,
    display_name: &str,
    byte_size: u64,
    nsfw: bool,
    verified_sfw: bool,
) -> HeroModDescriptor {
    HeroModDescriptor {
        hero_slug: hero_slug.into(),
        slice_sha256: slice_sha256.clone(),
        source: source.into(),
        gb_mod_id: if source == "gamebanana" { Some(1234) } else { None },
        gb_file_id: if source == "gamebanana" { Some(5678) } else { None },
        download_url: Some(if source == "gamebanana" {
            "https://files.gamebanana.com/mods/synthetic.vpk".into()
        } else {
            format!("/v1/slices/{slice_sha256}")
        }),
        display_name: display_name.into(),
        byte_size,
        has_visuals: true,
        has_audio: false,
        nsfw,
        verified_sfw,
        audio_layer: None,
        report_count: None,
    }
}

fn init_engine(base: &Path, stock: Arc<VpkArchive>, settings: Option<GlamourSettings>) -> Arc<GlamourEngine> {
    let addons = base.join("addons");
    let library = base.join("library");
    let cache = base.join("cache");
    let cfg_path = base.join("settings.json");
    std::fs::create_dir_all(&addons).unwrap();
    std::fs::create_dir_all(&library).unwrap();
    std::fs::create_dir_all(&cache).unwrap();
    if let Some(cfg) = settings {
        cfg.save(&cfg_path).unwrap();
    }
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
    .expect("initialize synthetic GlamourEngine")
}

#[test]
fn multi_match_audio_gen_rotation_state_isolation_and_windows_direct_pin() {
    let base = unique_temp_dir("rotation");
    let stock = build_synthetic_stock_vpk(&base);
    let library = base.join("library");
    std::fs::create_dir_all(&library).unwrap();

    let (atlas_audio_vpk, expected_mod_snd) = build_hero_audio_vpk_bytes("atlas", 2400);
    std::fs::write(library.join("atlas_custom_sfx.vpk"), &atlas_audio_vpk).unwrap();

    let stock_snd = stock.read_entry("sounds/abilities/atlas/cast.vsnd_c").unwrap();
    assert_ne!(expected_mod_snd, stock_snd);

    let engine = init_engine(&base, Arc::clone(&stock), None);
    let plan = engine.sound_plans.get("atlas").expect("atlas sound plan");
    let slot_stem = plan
        .stock_to_slot_stem
        .get("sounds/abilities/atlas/cast.vsnd")
        .expect("cast.vsnd mapped to rotating slot");

    // Pre-match (Hideout): sound_gen == 0 and r0 serves modded local audio.
    assert_eq!(engine.snapshot().sound_gen, 0);
    let slot_r0 = format!("sounds/glamour/atlas/r0/{slot_stem}_c");
    assert!(engine.bank.has_active_file("atlas", &slot_r0));
    assert_eq!(
        read_bank_slot_bytes(&engine, "atlas", &slot_r0, expected_mod_snd.len()),
        expected_mod_snd
    );

    // The same loadout keeps its paths across match starts.
    let _ = engine.on_match_found("match_1001".into());
    let snap_m1 = engine.snapshot();
    assert!(snap_m1.match_state.in_match);
    assert_eq!(snap_m1.match_state.match_id.as_deref(), Some("match_1001"));
    assert_eq!(snap_m1.sound_gen, 0);

    let slot_r1 = format!("sounds/glamour/atlas/r{}/{slot_stem}_c", snap_m1.sound_gen);
    assert!(
        engine.bank.has_active_file("atlas", &slot_r1),
        "Match 1 must immediately populate local audio in the announced generation"
    );
    assert_eq!(
        read_bank_slot_bytes(&engine, "atlas", &slot_r1, expected_mod_snd.len()),
        expected_mod_snd
    );

    // Populate a peer during Match 1 to confirm Match 2 cleanly isolates prior match peer state.
    let nano_skin_vpk = build_hero_skin_vpk_bytes("nano", "match1_peer");
    let nano_sha = sha256_hex(&nano_skin_vpk);
    let mut m1_mods = BTreeMap::new();
    m1_mods.insert(
        "nano".into(),
        make_descriptor(
            "nano",
            nano_sha.clone(),
            "gamebanana",
            "Match 1 Calico",
            nano_skin_vpk.len() as u64,
            false,
            true,
        ),
    );
    let needed = engine.process_room_state(
        &[PeerStateWire {
            device_id: "peer_match1_only".into(),
            roster_heroes: vec!["nano".into()],
            confirmed_hero: Some("nano".into()),
            mods: m1_mods,
        }],
        Instant::now() + Duration::from_secs(3),
    );
    assert_eq!(needed.len(), 1);
    assert!(
        engine
            .apply_downloaded_peer_mod("nano", &nano_sha, &nano_skin_vpk)
            .unwrap()
    );
    assert_eq!(engine.snapshot().match_state.peers.len(), 1);
    assert_eq!(
        engine.peer_confirmed_hero("peer_match1_only").as_deref(),
        Some("nano")
    );

    // End Match 1: match state cleared and peer nano reverted back to vanilla.
    engine.on_match_ended();
    let snap_after_m1 = engine.snapshot();
    assert!(!snap_after_m1.match_state.in_match);
    assert_eq!(snap_after_m1.match_state.match_id, None);
    assert!(snap_after_m1.match_state.peers.is_empty());
    assert!(engine.peer_confirmed_hero("peer_match1_only").is_none());
    assert!(engine.bank.active_hero_files("nano").is_none());

    // Match 2 keeps local audio and clears previous peer state.
    let _ = engine.on_match_found("match_2002".into());
    let snap_m2 = engine.snapshot();
    assert!(snap_m2.match_state.in_match);
    assert_eq!(snap_m2.match_state.match_id.as_deref(), Some("match_2002"));
    assert_eq!(snap_m2.sound_gen, 0);
    assert!(snap_m2.match_state.peers.is_empty());
    assert!(engine.peer_confirmed_hero("peer_match1_only").is_none());

    let slot_r2 = format!("sounds/glamour/atlas/r{}/{slot_stem}_c", snap_m2.sound_gen);
    assert!(
        engine.bank.has_active_file("atlas", &slot_r2),
        "Match 2 must immediately populate local audio in the announced generation"
    );
    assert_eq!(
        read_bank_slot_bytes(&engine, "atlas", &slot_r2, expected_mod_snd.len()),
        expected_mod_snd
    );

    // Windows DirectMaterialized mount mode pins sound_gen == 0 across match transitions and keeps r0 populated.
    engine.on_match_ended();
    engine.set_mount_mode("direct");
    let _ = engine.on_match_found("match_win_direct_1".into());
    assert_eq!(engine.snapshot().sound_gen, 0);
    assert!(engine.bank.has_active_file("atlas", &slot_r0));
    assert_eq!(
        read_bank_slot_bytes(&engine, "atlas", &slot_r0, expected_mod_snd.len()),
        expected_mod_snd
    );

    engine.on_match_ended();
    let _ = engine.on_match_found("match_win_direct_2".into());
    assert_eq!(engine.snapshot().sound_gen, 0);
    assert!(engine.bank.has_active_file("atlas", &slot_r0));

    engine.clear_crash_sentinel();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn asymmetric_unmodded_peer_visibility_trust_promotion_and_departure_pruning() {
    let base = unique_temp_dir("asymmetric");
    let stock = build_synthetic_stock_vpk(&base);
    let engine = init_engine(&base, Arc::clone(&stock), None);

    let _ = engine.on_match_found("match_asym_1".into());
    let deadline = Instant::now() + Duration::from_secs(3);

    // 1. Peer B joins with empty mods and no confirmed hero -> visible as "Waiting".
    let needed_wait = engine.process_room_state(
        &[PeerStateWire {
            device_id: "peer_b_unmodded".into(),
            roster_heroes: Vec::new(),
            confirmed_hero: None,
            mods: BTreeMap::new(),
        }],
        deadline,
    );
    assert!(needed_wait.is_empty());
    let peers_wait = engine.snapshot().match_state.peers;
    assert_eq!(peers_wait.len(), 1);
    assert_eq!(peers_wait[0].peer_id, "peer_b_unmodded");
    assert_eq!(peers_wait[0].hero_slug, "");
    assert_eq!(peers_wait[0].status, "Waiting");
    assert!(!peers_wait[0].trusted);
    let idx = engine.bank.chunks.iter().position(|c| c.slug == "nano").unwrap();
    let slot = engine.bank.chunks[idx].slots.iter().find(|s| s.path.ends_with(".vmdl_c")).unwrap();
    let first_read = || engine.bank.try_read_chunk_nonblocking(idx, slot.offset, 16);
    assert!(first_read().is_none(), "an empty join must not expose vanilla during startup sync");

    // 2. Peer B confirms hero ("nano") still with empty mods -> visible as "No mod".
    let needed_nomod = engine.process_room_state(
        &[PeerStateWire {
            device_id: "peer_b_unmodded".into(),
            roster_heroes: Vec::new(),
            confirmed_hero: Some("nano".into()),
            mods: BTreeMap::new(),
        }],
        deadline,
    );
    assert!(needed_nomod.is_empty());
    let peers_nomod = engine.snapshot().match_state.peers;
    assert_eq!(peers_nomod.len(), 1);
    assert_eq!(peers_nomod[0].peer_id, "peer_b_unmodded");
    assert_eq!(peers_nomod[0].hero_slug, "nano");
    assert_eq!(peers_nomod[0].status, "No mod");

    // 3. Peer A clicks Allow (trusted: Some(true)) -> persists in settings.trusted_peers.
    let trust_effect = engine
        .handle_ui_command(UiCommand::SetPeerOverride {
            peer_id: "peer_b_unmodded".into(),
            hidden: None,
            muted: None,
            trusted: Some(true),
        })
        .unwrap();
    assert!(matches!(trust_effect, UiCommandEffect::None));
    assert!(engine.settings().trusted_peers.contains("peer_b_unmodded"));
    let persisted = GlamourSettings::load_or_default(&engine.config_path);
    assert!(
        persisted.trusted_peers.contains("peer_b_unmodded"),
        "trusted peer must be persisted to settings.json"
    );
    assert!(engine.snapshot().match_state.peers[0].trusted);

    // 4. Peer B subsequently sends a personal R2 upload mod -> Peer A automatically schedules
    //    download because Peer B is already trusted, and applies it to "Loaded"!
    let peer_b_vpk = build_hero_skin_vpk_bytes("nano", "peer_b_r2_skin");
    let peer_b_sha = sha256_hex(&peer_b_vpk);
    let mut b_mods = BTreeMap::new();
    b_mods.insert(
        "nano".into(),
        make_descriptor(
            "nano",
            peer_b_sha.clone(),
            "r2",
            "Peer B Custom Calico",
            peer_b_vpk.len() as u64,
            false,
            false,
        ),
    );
    let needed_after_mod = engine.process_room_state(
        &[PeerStateWire {
            device_id: "peer_b_unmodded".into(),
            roster_heroes: vec!["nano".into()],
            confirmed_hero: Some("nano".into()),
            mods: b_mods,
        }],
        deadline,
    );
    assert_eq!(
        needed_after_mod.len(),
        1,
        "trusted peer's newly announced R2 mod must be scheduled for download automatically"
    );
    assert_eq!(needed_after_mod[0].0, "nano");
    assert_eq!(needed_after_mod[0].1, "peer_b_unmodded");
    assert!(first_read().is_none(), "the model must stay gated until its download completes");

    let applied = engine
        .apply_downloaded_peer_mod("nano", &peer_b_sha, &peer_b_vpk)
        .unwrap();
    assert!(applied);
    let mounted = engine.bank.active_hero_state("nano").unwrap();
    assert_eq!(first_read().unwrap(), mounted.files[&slot.path][..16]);
    let peers_loaded = engine.snapshot().match_state.peers;
    assert_eq!(peers_loaded.len(), 1);
    assert_eq!(peers_loaded[0].peer_id, "peer_b_unmodded");
    assert_eq!(peers_loaded[0].status, "Loaded");
    assert!(engine
        .bank
        .has_active_file("nano", "models/heroes_staging/nano/nano.vmdl_c"));

    // 5. Peer B disconnects -> pruned from UI and bank reverts hero back to vanilla.
    let needed_empty = engine.process_room_state(&[], deadline);
    assert!(needed_empty.is_empty());
    assert!(engine.snapshot().match_state.peers.is_empty());
    assert!(engine.peer_confirmed_hero("peer_b_unmodded").is_none());
    assert!(engine.bank.active_hero_files("nano").is_none());

    engine.clear_crash_sentinel();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn live_mid_match_settings_toggles_reevaluate_peers_and_local_fallbacks() {
    let base = unique_temp_dir("live_settings");
    let stock = build_synthetic_stock_vpk(&base);
    let library = base.join("library");
    std::fs::create_dir_all(&library).unwrap();

    // Install local skins on `atlas` (our match hero) and `forge` (an unmodded non-local hero).
    std::fs::write(
        library.join("local_atlas.vpk"),
        build_hero_skin_vpk_bytes("atlas", "local_atlas"),
    )
    .unwrap();
    std::fs::write(
        library.join("local_forge.vpk"),
        build_hero_skin_vpk_bytes("forge", "local_forge"),
    )
    .unwrap();

    let engine = init_engine(&base, Arc::clone(&stock), None);
    let _ = engine.on_match_found("match_settings_1".into());

    // Report local hero = `atlas` so `forge` is an unmodded non-local hero.
    engine
        .handle_ui_command(UiCommand::ReportRoster {
            local_hero_slug: Some("atlas".into()),
            players: vec![
                RosterPlayerReport {
                    hero_slug: "atlas".into(),
                    player_name: "LocalPlayer".into(),
                    is_local: true,
                    team: "ally".into(),
                },
                RosterPlayerReport {
                    hero_slug: "nano".into(),
                    player_name: "StrangerNano".into(),
                    is_local: false,
                    team: "enemy".into(),
                },
                RosterPlayerReport {
                    hero_slug: "chrono".into(),
                    player_name: "NsfwChrono".into(),
                    is_local: false,
                    team: "enemy".into(),
                },
                RosterPlayerReport {
                    hero_slug: "forge".into(),
                    player_name: "UnmoddedForge".into(),
                    is_local: false,
                    team: "ally".into(),
                },
            ],
        })
        .unwrap();

    let stranger_vpk = build_hero_skin_vpk_bytes("nano", "stranger_r2");
    let stranger_sha = sha256_hex(&stranger_vpk);
    let mut stranger_mods = BTreeMap::new();
    stranger_mods.insert(
        "nano".into(),
        make_descriptor(
            "nano",
            stranger_sha.clone(),
            "r2",
            "Stranger R2 Calico",
            stranger_vpk.len() as u64,
            false,
            false,
        ),
    );

    let nsfw_vpk = build_hero_skin_vpk_bytes("chrono", "nsfw_gb");
    let nsfw_sha = sha256_hex(&nsfw_vpk);
    let mut nsfw_mods = BTreeMap::new();
    nsfw_mods.insert(
        "chrono".into(),
        make_descriptor(
            "chrono",
            nsfw_sha.clone(),
            "gamebanana",
            "NSFW Paradox",
            nsfw_vpk.len() as u64,
            true,
            false,
        ),
    );

    let initial_needed = engine.process_room_state(
        &[
            PeerStateWire {
                device_id: "peer_stranger".into(),
                roster_heroes: vec!["nano".into()],
                confirmed_hero: Some("nano".into()),
                mods: stranger_mods,
            },
            PeerStateWire {
                device_id: "peer_nsfw".into(),
                roster_heroes: vec!["chrono".into()],
                confirmed_hero: Some("chrono".into()),
                mods: nsfw_mods,
            },
        ],
        Instant::now() + Duration::from_secs(3),
    );
    assert!(initial_needed.is_empty());

    let peer_status = |slug: &str| -> String {
        engine
            .snapshot()
            .match_state
            .peers
            .into_iter()
            .find(|p| p.hero_slug == slug)
            .map(|p| p.status)
            .unwrap_or_default()
    };
    assert_eq!(peer_status("nano"), "Blocked: Unverified Upload");
    assert_eq!(peer_status("chrono"), "Blocked: NSFW");

    // 1. Toggle `allow_stranger_uploads: true` -> schedules download for `nano`, keeps `chrono` NSFW-blocked.
    let eff_stranger = engine
        .handle_ui_command(UiCommand::UpdateSettings {
            patch: SettingsPatch {
                allow_stranger_uploads: Some(true),
                ..Default::default()
            },
        })
        .unwrap();
    match eff_stranger {
        UiCommandEffect::FetchTrustedPeers(list) => {
            assert_eq!(list.len(), 1);
            assert_eq!(list[0].0, "nano");
            assert_eq!(list[0].1.slice_sha256, stranger_sha);
        }
        other => panic!("expected FetchTrustedPeers for nano, got {other:?}"),
    }
    assert_eq!(peer_status("nano"), "Downloading");
    assert_eq!(peer_status("chrono"), "Blocked: NSFW");
    assert!(
        engine
            .apply_downloaded_peer_mod("nano", &stranger_sha, &stranger_vpk)
            .unwrap()
    );
    assert_eq!(peer_status("nano"), "Loaded");

    // Toggle `allow_stranger_uploads: false` -> `nano` flips back to "Blocked: Unverified Upload" & reverts!
    let _ = engine
        .handle_ui_command(UiCommand::UpdateSettings {
            patch: SettingsPatch {
                allow_stranger_uploads: Some(false),
                ..Default::default()
            },
        })
        .unwrap();
    assert_eq!(peer_status("nano"), "Blocked: Unverified Upload");
    assert!(engine.bank.active_hero_files("nano").is_none());

    // 2. Toggle `hide_nsfw: false` -> schedules download for `chrono`!
    let eff_nsfw_off = engine
        .handle_ui_command(UiCommand::UpdateSettings {
            patch: SettingsPatch {
                hide_nsfw: Some(false),
                ..Default::default()
            },
        })
        .unwrap();
    match eff_nsfw_off {
        UiCommandEffect::FetchTrustedPeers(list) => {
            assert_eq!(list.len(), 1);
            assert_eq!(list[0].0, "chrono");
            assert_eq!(list[0].1.slice_sha256, nsfw_sha);
        }
        other => panic!("expected FetchTrustedPeers for chrono, got {other:?}"),
    }
    assert!(
        engine
            .apply_downloaded_peer_mod("chrono", &nsfw_sha, &nsfw_vpk)
            .unwrap()
    );
    assert_eq!(peer_status("chrono"), "Loaded");

    // Toggle `hide_nsfw: true` -> `chrono` immediately flips back to "Blocked: NSFW" and reverts!
    let _ = engine
        .handle_ui_command(UiCommand::UpdateSettings {
            patch: SettingsPatch {
                hide_nsfw: Some(true),
                ..Default::default()
            },
        })
        .unwrap();
    assert_eq!(peer_status("chrono"), "Blocked: NSFW");
    assert!(engine.bank.active_hero_files("chrono").is_none());

    // 3. Toggle `vanilla_when_peer_unmodded: true` -> non-local unmodded `forge` reverts to vanilla
    //    while our own local hero `atlas` stays modded!
    assert!(engine.bank.active_hero_files("atlas").is_some());
    assert!(engine.bank.active_hero_files("forge").is_some());
    let _ = engine
        .handle_ui_command(UiCommand::UpdateSettings {
            patch: SettingsPatch {
                vanilla_when_peer_unmodded: Some(true),
                ..Default::default()
            },
        })
        .unwrap();
    assert!(
        engine.bank.active_hero_files("atlas").is_some(),
        "local hero must remain modded when vanilla_when_peer_unmodded=true"
    );
    assert!(
        engine.bank.active_hero_files("forge").is_none(),
        "unmodded non-local hero must revert to vanilla when vanilla_when_peer_unmodded=true"
    );

    // Turning `vanilla_when_peer_unmodded: false` restores local skin on `forge`.
    let _ = engine
        .handle_ui_command(UiCommand::UpdateSettings {
            patch: SettingsPatch {
                vanilla_when_peer_unmodded: Some(false),
                ..Default::default()
            },
        })
        .unwrap();
    assert!(engine.bank.active_hero_files("forge").is_some());

    // 4. Master toggle `enabled: false` -> all heroes revert to vanilla and active shareables empty.
    let _ = engine
        .handle_ui_command(UiCommand::UpdateSettings {
            patch: SettingsPatch {
                enabled: Some(false),
                ..Default::default()
            },
        })
        .unwrap();
    assert!(engine.bank.active_hero_files("atlas").is_none());
    assert!(engine.bank.active_hero_files("forge").is_none());
    assert!(engine.active_shareable_loadouts().is_empty());

    // Re-enabling `enabled: true` restores local mods cleanly.
    let _ = engine
        .handle_ui_command(UiCommand::UpdateSettings {
            patch: SettingsPatch {
                enabled: Some(true),
                ..Default::default()
            },
        })
        .unwrap();
    assert!(engine.bank.active_hero_files("atlas").is_some());
    assert!(engine.bank.active_hero_files("forge").is_some());

    engine.clear_crash_sentinel();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn model_generations_reuse_the_same_skin_and_defer_a_third_read_skin() {
    let base = unique_temp_dir("stable_models");
    let stock = build_synthetic_stock_vpk(&base);
    let library = base.join("library");
    std::fs::create_dir_all(&library).unwrap();
    for name in ["first", "second", "third"] {
        std::fs::write(library.join(format!("{name}.vpk")), build_hero_skin_vpk_bytes("forge", name)).unwrap();
    }
    let engine = init_engine(&base, stock, None);
    let lib = engine.local_library_snapshot();
    let select = |i: usize| {
        let id = &lib.by_hero["forge"][i].id;
        engine.select_local_mod_slot("forge", Some(id.clone()), Some("skin")).unwrap();
        engine.bank.active_hero_state("forge")
    };
    let read = |i| {
        let state = select(i).unwrap();
        let path = format!("models/glamour/forge/r{}/mat_00.vmat_c", state.model_gen);
        let expected = &state.files[&path];
        assert_eq!(read_bank_slot_bytes(&engine, "forge", &path, expected.len()), **expected);
        state.model_gen
    };
    let first = read(0);
    let path = format!("models/glamour/forge/r{first}/mat_00.vmat_c");
    let material = read_bank_slot_bytes(&engine, "forge", &path, 4096);
    assert_ne!(read(1), first);
    assert_eq!(read_bank_slot_bytes(&engine, "forge", &path, 4096), material);
    assert_eq!(read(0), first);
    assert!(select(2).is_none());
    assert_eq!(read(0), first);
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn exhausted_audio_generations_preserve_bytes_until_a_known_selection_returns() {
    let base = unique_temp_dir("exhausted_audio");
    let stock = build_synthetic_stock_vpk(&base);
    let library = base.join("library");
    std::fs::create_dir_all(&library).unwrap();
    for i in 0..5 {
        let bytes = build_hero_audio_vpk_bytes("atlas", 2000 + i * 400).0;
        std::fs::write(library.join(format!("{i}.vpk")), bytes).unwrap();
    }
    let engine = init_engine(&base, stock, None);
    let lib = engine.local_library_snapshot();
    let stem = &engine.sound_plans["atlas"].stock_to_slot_stem["sounds/abilities/atlas/cast.vsnd"];
    let select = |i: usize| {
        let id = &lib.by_hero["atlas"][i].id;
        engine.select_local_mod_slot("atlas", Some(id.clone()), Some("audio")).unwrap();
        let path = format!("sounds/glamour/atlas/r{}/{stem}_c", engine.sound_gen());
        (engine.sound_gen(), read_bank_slot_bytes(&engine, "atlas", &path, 4096))
    };
    let mut first = BTreeMap::new();
    for i in 0..4 {
        let (generation, bytes) = select(i);
        assert!(first.insert(generation, bytes).is_none());
        assert!(!engine.snapshot().audio_restart_pending);
    }
    let (generation, bytes) = select(4);
    assert_eq!(bytes, first[&generation]);
    assert!(engine.snapshot().audio_restart_pending);
    let (generation, bytes) = select(0);
    assert_eq!(bytes, first[&generation]);
    assert!(!engine.snapshot().audio_restart_pending);
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn exhausted_audio_generations_favor_the_heroes_in_the_match() {
    let base = unique_temp_dir("exhausted_audio_heroes");
    let stock = build_synthetic_stock_vpk(&base);
    let library = base.join("library");
    std::fs::create_dir_all(&library).unwrap();
    for (n, slug) in ["atlas", "nano", "chrono"].into_iter().enumerate() {
        for i in 0..3 {
            let bytes = build_hero_audio_vpk_bytes(slug, 2000 + (n * 3 + i) as i16 * 400).0;
            std::fs::write(library.join(format!("{slug}{i}.vpk")), bytes).unwrap();
        }
    }
    let engine = init_engine(&base, stock, Some(GlamourSettings {
        vanilla_when_peer_unmodded: false, ..Default::default()
    }));
    let lib = engine.local_library_snapshot();
    let select = |slug: &str, i: usize| {
        let id = &lib.by_hero[slug][i].id;
        engine.select_local_mod_slot(slug, Some(id.clone()), Some("audio")).unwrap();
        let stem = &engine.sound_plans[slug].stock_to_slot_stem[&format!("sounds/abilities/{slug}/cast.vsnd")];
        let path = format!("sounds/glamour/{slug}/r{}/{stem}_c", engine.sound_gen());
        (engine.sound_gen(), read_bank_slot_bytes(&engine, slug, &path, 4096))
    };
    // Each generation ends up holding a sound the game read for at least one hero.
    let mut heard: Vec<Vec<u8>> = Vec::new();
    for (slug, i, generation) in [
        ("atlas", 0, 0), ("nano", 1, 1), ("atlas", 1, 2), ("chrono", 1, 3), ("nano", 2, 2), ("chrono", 2, 2),
    ] {
        let (at, bytes) = select(slug, i);
        assert_eq!(at, generation, "{slug} {i}");
        assert!(!heard.contains(&bytes));
        heard.push(bytes);
    }

    engine.on_match_found("full".to_string());
    engine.on_map_loading("start");
    engine.handle_ui_command(UiCommand::ReportRoster {
        local_hero_slug: Some("atlas".into()),
        players: vec![RosterPlayerReport {
            hero_slug: "atlas".into(), player_name: "Local".into(), is_local: true, team: "ally".into(),
        }],
    }).unwrap();
    let (generation, bytes) = select("atlas", 2);
    assert_eq!(generation, 3);
    assert!(!heard.contains(&bytes));
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn unpatchable_soundstack_turns_off_sound_switching_but_keeps_skins() {
    let base = unique_temp_dir("unpatchable_soundstack");
    let stock = build_synthetic_stock(&base, b"changed by an update".to_vec(), &[]);
    let library = base.join("library");
    std::fs::create_dir_all(&library).unwrap();
    std::fs::write(library.join("skin.vpk"), build_hero_skin_vpk_bytes("atlas", "festive")).unwrap();
    std::fs::write(library.join("sound.vpk"), build_hero_audio_vpk_bytes("atlas", 2400).0).unwrap();
    let engine = init_engine(&base, stock, None);
    assert!(engine.sound_plans.is_empty());
    let lib = engine.local_library_snapshot();
    let slices = &lib.by_hero["atlas"];
    for (slice, slot) in [(slices.iter().find(|m| m.has_audio), "audio"), (slices.iter().find(|m| m.has_visuals), "skin")] {
        engine.select_local_mod_slot("atlas", Some(slice.unwrap().id.clone()), Some(slot)).unwrap();
    }
    let state = engine.bank.active_hero_state("atlas").unwrap();
    let path = format!("models/glamour/atlas/r{}/mat_00.vmat_c", state.model_gen);
    let expected = &state.files[&path];
    assert_eq!(read_bank_slot_bytes(&engine, "atlas", &path, expected.len()), **expected);
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn unchanged_matches_keep_audio_and_changed_loadouts_reuse_read_generations() {
    let base = unique_temp_dir("stable_loadout");
    let stock = build_synthetic_stock_vpk(&base);
    let library = base.join("library");
    std::fs::create_dir_all(&library).unwrap();
    for (name, amplitude) in [("a", 2300), ("b", 3300)] {
        let bytes = build_hero_audio_vpk_bytes("atlas", amplitude).0;
        std::fs::write(library.join(format!("{name}.vpk")), bytes).unwrap();
    }
    let engine = init_engine(&base, stock, Some(GlamourSettings {
        vanilla_when_peer_unmodded: false, ..Default::default()
    }));
    let lib = engine.local_library_snapshot();
    let choices = &lib.by_hero["atlas"];
    let select = |i: usize| engine.select_local_mod_slot("atlas", Some(choices[i].id.clone()), Some("audio")).unwrap();
    let sample = || {
        let stem = &engine.sound_plans["atlas"].stock_to_slot_stem["sounds/abilities/atlas/cast.vsnd"];
        let path = format!("sounds/glamour/atlas/r{}/{stem}_c", engine.sound_gen());
        read_bank_slot_bytes(&engine, "atlas", &path, 4096)
    };
    select(0);
    let first = engine.sound_gen();
    let before = sample();
    for n in 0..8 {
        engine.on_match_found(format!("same-{n}"));
        engine.bank.release_match_handshake();
        assert_eq!(engine.sound_gen(), first);
        assert_eq!(sample(), before);
        engine.on_match_ended();
        assert_eq!(engine.sound_gen(), first);
    }
    select(1);
    assert_ne!(engine.sound_gen(), first);
    assert_ne!(sample(), before);
    select(0);
    assert_eq!(engine.sound_gen(), first);
    assert_eq!(sample(), before);
    assert!(!serde_json::to_value(engine.snapshot()).unwrap()["audioRestartPending"].as_bool().unwrap());
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn original_sound_paths_rescan_mask_addons_and_never_enter_peer_slices() {
    use glamour_vfs::layout::LOCAL_AUDIO;
    use glamour_vfs::windows_mount::materialize_compact_fallback;

    let base = unique_temp_dir("local_sounds");
    let music = "sounds/music/intro.vsnd_c";
    let ui = "sounds/ui/click.vsnd_c";
    let world = "sounds/world/bell.vsnd_c";
    let hero = "sounds/abilities/atlas/cast.vsnd_c";
    let extra = "sounds/abilities/atlas/unmapped.vsnd_c";
    let vanilla = make_pcm16_vsnd_bytes(800);
    let stock = build_synthetic_stock_with_sounds(&base, &[music, ui, world, extra]);
    let engine = init_engine(&base, stock.clone(), None);
    let first = base.join("addons/pak01_dir.vpk");
    let second = base.join("library/second.vpk");
    let dedicated = make_pcm16_vsnd_bytes(3000);
    let a = make_pcm16_vsnd_bytes(1600);
    let b = make_pcm16_vsnd_bytes(2400);
    let pack = |sound: &[u8]| {
        let mut paths: Vec<_> = TEST_HEROES.iter()
            .map(|slug| format!("sounds/abilities/{slug}/cast.vsnd_c"))
            .collect();
        paths.extend([music, ui, world, extra].map(String::from));
        build_vpk_bytes(&paths.iter().map(|p| (p.as_str(), sound)).collect::<Vec<_>>())
    };
    std::fs::write(&first, pack(&a)).unwrap();
    std::fs::write(&second, pack(&b)).unwrap();
    std::fs::write(base.join("addons/pak02_dir.vpk"), build_vpk_bytes(&[(ui, &dedicated)])).unwrap();
    std::fs::write(base.join("library/atlas.vpk"), build_vpk_bytes(&[(hero, &dedicated)])).unwrap();
    engine.rescan_local_library().unwrap();
    let lib = engine.local_library_snapshot();
    let id = |path: &Path| lib.universal_packs.iter().find(|p| p.source_vpk_path == path)
        .unwrap().pack_id.as_str();
    let first_reads = std::cell::RefCell::new(BTreeMap::new());
    let check = |engine: &GlamourEngine, path: &str, expected: &[u8]| {
        let (idx, _) = engine.bank.locate_slot(LOCAL_AUDIO, path).unwrap();
        assert_eq!(engine.bank.read_slot_exact_bytes(idx, path).unwrap().as_slice(), expected, "{path}");
        let mut ledger = first_reads.borrow_mut();
        let first = ledger.entry(path.to_owned()).or_insert_with(|| expected.to_vec());
        assert_eq!(&read_bank_slot_bytes(engine, LOCAL_AUDIO, path, first.len()), first, "{path}");
    };
    check(&engine, music, &a);
    engine.select_global_pack(id(&second), true, Some("audio")).unwrap();
    engine.select_global_pack(id(&first), false, None).unwrap();
    engine.select_global_pack(id(&first), true, Some("skin")).unwrap();
    for path in [world, music, extra] {
        check(&engine, path, &b);
    }
    check(&engine, ui, &dedicated);
    check(&engine, hero, &dedicated);
    let nano = lib.find_mod("nano", &lib.find_universal_pack(id(&second)).unwrap().hero_mods["nano"]).unwrap();
    let (bytes, _) = lib.export_hero_slice_vpk(nano).unwrap();
    let peer = VpkArchive::open_untrusted_inline_from_bytes(bytes, 1024 * 1024).unwrap();
    assert_eq!(peer.entries.len(), 1);
    assert!(peer.contains("sounds/abilities/nano/cast.vsnd_c"));

    // A hero-only choice must not change the global pack. Vanilla is explicit.
    engine.select_local_mod_slot("atlas", None, Some("audio")).unwrap();
    check(&engine, hero, &vanilla);
    check(&engine, extra, &vanilla);
    check(&engine, world, &b);
    for enabled in [false, true] {
        engine.handle_ui_command(UiCommand::UpdateSettings {
            patch: SettingsPatch { enabled: Some(enabled), ..Default::default() },
        }).unwrap();
        check(&engine, music, if enabled { &b } else { &vanilla });
    }
    let hidden = second.with_extension("disabled");
    std::fs::rename(&second, &hidden).unwrap();
    engine.rescan_local_library().unwrap();
    check(&engine, music, &vanilla);
    check(&engine, "sounds/abilities/nano/cast.vsnd_c", &vanilla);
    assert_eq!(read_bank_slot_bytes(&engine, LOCAL_AUDIO, world, b.len()), b);
    std::fs::rename(hidden, &second).unwrap();
    engine.rescan_local_library().unwrap();
    check(&engine, music, &b);
    engine.select_global_pack(id(&second), false, Some("audio")).unwrap();
    drop(engine);
    first_reads.borrow_mut().clear();
    let engine = init_engine(&base, stock, None);
    check(&engine, world, &vanilla);
    check(&engine, ui, &dedicated);
    let report = materialize_compact_fallback(&engine.bank, base.join("direct")).unwrap();
    let direct = VpkArchive::open(report.dir_vpk_path).unwrap();
    assert!(direct.read_entry(music).unwrap() == vanilla);
    assert!(direct.read_entry(ui).unwrap() == dedicated);
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn global_broad_pack_protection_respects_override_custom() {
    let base = unique_temp_dir("broad_pack");
    let stock = build_synthetic_stock_vpk(&base);
    let library = base.join("library");
    std::fs::create_dir_all(&library).unwrap();

    // Install a dedicated single-hero skin for `nano` (pack_hero_count == 1) AND
    // a broad 12-hero universal skin pack (pack_hero_count == 12 >= 10).
    std::fs::write(
        library.join("dedicated_calico_skin.vpk"),
        build_hero_skin_vpk_bytes("nano", "dedicated_calico"),
    )
    .unwrap();
    std::fs::write(
        library.join("universal_12_hero_skins.vpk"),
        build_broad_skin_pack_vpk_bytes(TEST_HEROES, "broad_pack_skin"),
    )
    .unwrap();

    let engine = init_engine(&base, Arc::clone(&stock), None);
    let snap0 = engine.snapshot();
    assert_eq!(snap0.global_packs.len(), 1);
    let pack = &snap0.global_packs[0];
    assert_eq!(pack.hero_count, TEST_HEROES.len());
    assert!(pack.hero_count >= 10);
    let pack_id = pack.pack_id.clone();

    let nano0 = snap0
        .local_heroes
        .iter()
        .find(|h| h.slug == "nano")
        .unwrap();
    let dedicated_nano_id = nano0
        .installed_mods
        .iter()
        .find(|m| m.pack_hero_count == 1)
        .expect("dedicated single-hero nano mod")
        .id
        .clone();
    let broad_nano_id = nano0
        .installed_mods
        .iter()
        .find(|m| m.pack_id.as_deref() == Some(pack_id.as_str()))
        .expect("broad pack nano mod")
        .id
        .clone();
    assert_ne!(dedicated_nano_id, broad_nano_id);

    // Disable the broad pack across all heroes while keeping `nano`'s dedicated single-hero skin active.
    engine
        .handle_ui_command(UiCommand::SelectGlobalPack {
            pack_id: pack_id.clone(),
            enabled: false,
            slot: Some("skin".into()),
            override_custom: false,
        })
        .unwrap();
    engine
        .handle_ui_command(UiCommand::SelectLocalMod {
            hero_slug: "nano".into(),
            mod_id: Some(dedicated_nano_id.clone()),
            slot: Some("skin".into()),
        })
        .unwrap();

    let snap_disabled = engine.snapshot();
    assert_eq!(snap_disabled.global_packs[0].active_hero_count, 0);
    assert_eq!(
        snap_disabled
            .local_heroes
            .iter()
            .find(|h| h.slug == "nano")
            .unwrap()
            .active_skin_mod_id
            .as_deref(),
        Some(dedicated_nano_id.as_str())
    );
    assert_eq!(
        snap_disabled
            .local_heroes
            .iter()
            .find(|h| h.slug == "atlas")
            .unwrap()
            .active_skin_mod_id,
        None
    );

    // Enable broad pack with `override_custom: false`:
    // MUST preserve `nano`'s dedicated skin while activating the other 11 heroes!
    engine
        .handle_ui_command(UiCommand::SelectGlobalPack {
            pack_id: pack_id.clone(),
            enabled: true,
            slot: None,
            override_custom: false,
        })
        .unwrap();

    let snap_preserved = engine.snapshot();
    assert_eq!(
        snap_preserved.global_packs[0].active_hero_count,
        TEST_HEROES.len() - 1
    );
    assert_eq!(
        snap_preserved.global_packs[0].active_skin_count,
        TEST_HEROES.len() - 1
    );
    for hero in &snap_preserved.local_heroes {
        if hero.slug == "nano" {
            assert_eq!(
                hero.active_skin_mod_id.as_deref(),
                Some(dedicated_nano_id.as_str()),
                "override_custom=false must preserve dedicated single-hero skin on nano"
            );
        } else {
            let expected_broad = hero
                .installed_mods
                .iter()
                .find(|m| m.pack_id.as_deref() == Some(pack_id.as_str()))
                .unwrap()
                .id
                .as_str();
            assert_eq!(
                hero.active_skin_mod_id.as_deref(),
                Some(expected_broad),
                "other hero '{}' must receive broad pack skin",
                hero.slug
            );
        }
    }

    // Enable broad pack with `override_custom: true`:
    // MUST now override `nano`'s dedicated skin too, bringing all 12 heroes onto the broad pack!
    engine
        .handle_ui_command(UiCommand::SelectGlobalPack {
            pack_id: pack_id.clone(),
            enabled: true,
            slot: None,
            override_custom: true,
        })
        .unwrap();

    let snap_overridden = engine.snapshot();
    assert_eq!(
        snap_overridden.global_packs[0].active_hero_count,
        TEST_HEROES.len()
    );
    assert_eq!(
        snap_overridden
            .local_heroes
            .iter()
            .find(|h| h.slug == "nano")
            .unwrap()
            .active_skin_mod_id
            .as_deref(),
        Some(broad_nano_id.as_str()),
        "override_custom=true must override dedicated single-hero skin on nano"
    );

    let _ = std::fs::remove_dir_all(&base);
}

struct MockReconnectState {
    peers: Vec<PeerStateWire>,
    conn_counter: AtomicUsize,
    drop_first_conn: bool,
    events_tx: mpsc::UnboundedSender<(usize, Value)>,
    seen_match_ids: Mutex<Vec<String>>,
}

async fn mock_reconnect_ws(
    State(st): State<Arc<MockReconnectState>>,
    AxumPath(match_id): AxumPath<String>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_reconnect_socket(socket, st, match_id))
}

async fn handle_reconnect_socket(
    socket: WebSocket,
    st: Arc<MockReconnectState>,
    match_id: String,
) {
    let conn_id = st.conn_counter.fetch_add(1, Ordering::SeqCst) + 1;
    st.seen_match_ids.lock().unwrap().push(match_id.clone());

    let (mut sender, mut receiver) = socket.split();
    let match_sha = sha256_hex(match_id.as_bytes());

    while let Some(Ok(frame)) = receiver.next().await {
        let Message::Text(txt) = frame else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&txt) else {
            continue;
        };
        let msg_type = val["type"].as_str().unwrap_or("");
        if msg_type == "ping" {
            let _ = sender
                .send(Message::Text(r#"{"type":"pong"}"#.to_string().into()))
                .await;
            continue;
        }
        if msg_type == "join" {
            let pub_key = val["pubKeyHex"].as_str().unwrap_or("");
            let ts = val["ts"].as_u64().unwrap_or(0);
            let sig = val["sig"].as_str().unwrap_or("");
            assert!(
                DeviceIdentity::verify_signature(pub_key, ts, "join", &match_sha, sig),
                "join frame on conn #{conn_id} must carry a valid Ed25519 signature"
            );
        }

        let _ = st.events_tx.send((conn_id, val.clone()));

        if msg_type == "join" {
            let room_state = serde_json::json!({
                "type": "room_state",
                "matchId": match_id,
                "peers": st.peers,
            })
            .to_string();
            let _ = sender.send(Message::Text(room_state.into())).await;

            // Force-drop connection #1 from the server side to exercise automatic reconnect!
            if conn_id == 1 && st.drop_first_conn {
                let _ = sender.close().await;
                return;
            }
        } else if msg_type == "leave" {
            let _ = sender.close().await;
            return;
        }
    }
}

#[tokio::test]
async fn slow_audio_layers_cannot_starve_cached_skins_in_the_same_room() {
    let base = unique_temp_dir("slow_audio");
    let stock = build_synthetic_stock_vpk(&base);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let engine = init_engine(&base, stock, Some(GlamourSettings {
        server_url: format!("http://{}", listener.local_addr().unwrap()),
        allow_stranger_custom_skins: true,
        allow_stranger_custom_audio: true,
        ..Default::default()
    }));
    let mut mods = BTreeMap::new();
    let mut sounds = BTreeMap::new();
    // Even when the roster sorts three standalone SFX packs first, none
    // should occupy a worker needed by the match's waiting models.
    let audio_only = ["atlas", "bebop", "chrono"];
    for slug in audio_only {
        let (audio, _) = build_hero_audio_vpk_bytes(slug, 2400);
        let sha = sha256_hex(&audio);
        let mut desc = make_descriptor(slug, sha.clone(), "r2", "SFX", audio.len() as u64, false, false);
        desc.has_visuals = false;
        desc.has_audio = true;
        sounds.insert(sha, audio);
        mods.insert(slug.to_string(), desc);
    }
    for slug in ["drifter", "forge", "haze", "nano"] {
        let skin = build_hero_skin_vpk_bytes(slug, "cached");
        let sha = sha256_hex(&skin);
        let cache = engine.cached_blob_path(&sha);
        std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
        std::fs::write(cache, &skin).unwrap();
        let mut desc = make_descriptor(slug, sha, "r2", "Skin", skin.len() as u64, false, false);
        let (audio, _) = build_hero_audio_vpk_bytes(slug, 2700);
        desc.audio_layer = Some(AudioLayerDescriptor {
            slice_sha256: sha256_hex(&audio),
            byte_size: audio.len() as u64,
            source: "r2".into(),
            display_name: "Voice".into(),
            gb_mod_id: None, gb_file_id: None, download_url: None,
            nsfw: false, verified_sfw: false, report_count: None,
        });
        sounds.insert(sha256_hex(&audio), audio);
        mods.insert(slug.to_string(), desc);
    }
    let state = Arc::new(MockReconnectState {
        conn_counter: AtomicUsize::new(0),
        drop_first_conn: false,
        events_tx: mpsc::unbounded_channel().0,
        seen_match_ids: Mutex::new(Vec::new()),
        peers: vec![PeerStateWire {
            device_id: "publisher".into(),
            roster_heroes: audio_only.map(String::from).to_vec(),
            confirmed_hero: None,
            mods,
        }],
    });
    let (release, hold) = tokio::sync::watch::channel(false);
    let app = Router::new()
        .route("/v1/match/{match_id}/ws", get(mock_reconnect_ws))
        .route("/v1/slices/{hash}", get(move |AxumPath(hash): AxumPath<String>| {
            let bytes = sounds[&hash].clone();
            let mut hold = hold.clone();
            async move {
                hold.wait_for(|released| *released).await.unwrap();
                bytes
            }
        }))
        .with_state(state);
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = SyncClient::new(Arc::clone(&engine));
    let budget = engine.on_match_found("slow_audio".into());
    let (tx, rx) = mpsc::channel(1);
    let task = tokio::spawn(async move {
        client.run_match_session("slow_audio".into(), budget, rx).await;
    });
    for with_audio in [false, true] {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let peers = engine.snapshot().match_state.peers;
                if peers.len() == 7 && peers.iter().all(|p| {
                    if p.has_visuals {
                        p.status == "Loaded" && !p.missed_window
                            && (!with_audio || p.audio_status.as_deref() == Some("Loaded"))
                    } else {
                        !with_audio || p.status == "Loaded"
                    }
                })
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap_or_else(|_| panic!("room stalled with_audio={with_audio}"));
        release.send_replace(true);
    }
    tx.send(()).await.unwrap();
    task.await.unwrap();
    server.abort();
    let _ = std::fs::remove_dir_all(base);
}

#[tokio::test]
async fn live_ws_match_session_reconnects_reannounces_loadout_and_sends_hero_confirmed() {
    let base = unique_temp_dir("ws_reconnect");
    let stock = build_synthetic_stock_vpk(&base);
    let library = base.join("library");
    std::fs::create_dir_all(&library).unwrap();

    // Install a local skin on `nano` so we can publish its descriptor mid-session.
    let nano_skin_bytes = build_hero_skin_vpk_bytes("nano", "ws_reannounce_skin");
    std::fs::write(library.join("ws_nano_skin.vpk"), &nano_skin_bytes).unwrap();

    let (events_tx, mut events_rx) = mpsc::unbounded_channel::<(usize, Value)>();
    let srv_state = Arc::new(MockReconnectState {
        peers: vec![],
        conn_counter: AtomicUsize::new(0),
        drop_first_conn: true,
        events_tx,
        seen_match_ids: Mutex::new(Vec::new()),
    });
    let app = Router::new()
        .route("/v1/match/{match_id}/ws", get(mock_reconnect_ws))
        .with_state(Arc::clone(&srv_state));
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let cfg = GlamourSettings {
        server_url: format!("http://{addr}"),
        ..Default::default()
    };
    let engine = init_engine(&base, Arc::clone(&stock), Some(cfg));
    let client = SyncClient::new(Arc::clone(&engine));

    let match_key = "room_reconnect_test_001".to_string();
    let wait_budget = engine.on_match_found("990011".into());
    let (cancel_tx, cancel_rx) = mpsc::channel(1);
    let sc = client.clone();
    let mk = match_key.clone();
    let session_task = tokio::spawn(async move {
        sc.run_match_session(mk, wait_budget, cancel_rx).await;
    });

    // 1. First connection sends initial `join` (with 0 published mods), then server force-drops conn #1.
    let (conn1, msg1) = tokio::time::timeout(Duration::from_secs(3), events_rx.recv())
        .await
        .expect("timed out waiting for initial WS join")
        .expect("event channel closed");
    assert_eq!(conn1, 1);
    assert_eq!(msg1["type"], "join");
    assert!(msg1["mods"].as_object().unwrap().is_empty());

    // 2. Client must automatically reconnect on conn #2 and re-send `join`!
    let (conn2, msg2) = tokio::time::timeout(Duration::from_secs(5), events_rx.recv())
        .await
        .expect("timed out waiting for automatic WS reconnect + re-join")
        .expect("event channel closed");
    assert_eq!(conn2, 2, "client must establish a fresh WS connection after server drop");
    assert_eq!(msg2["type"], "join");
    assert_eq!(msg2["deviceId"], engine.identity.device_id);

    // 3. Publish `nano` loadout descriptor (fires `loadout_updated_tx`) -> client must automatically
    //    re-send an updated `join` containing the newly published descriptor!
    let nano_loadout = engine
        .active_shareable_loadouts()
        .get("nano")
        .cloned()
        .expect("nano active shareable loadout");
    let slice_key = nano_loadout.slice_key().expect("nano slice_key");
    let published_sha = sha256_hex(&nano_skin_bytes);
    engine.register_published_descriptor(
        slice_key,
        make_descriptor(
            "nano",
            published_sha.clone(),
            "r2",
            "WS Reannounced Calico",
            nano_skin_bytes.len() as u64,
            false,
            false,
        ),
    );

    let (conn_upd, msg_upd) = tokio::time::timeout(Duration::from_secs(3), events_rx.recv())
        .await
        .expect("timed out waiting for updated join after register_published_descriptor")
        .expect("event channel closed");
    assert_eq!(conn_upd, 2);
    assert_eq!(msg_upd["type"], "join");
    let upd_mods = msg_upd["mods"].as_object().expect("mods map in updated join");
    assert_eq!(
        upd_mods
            .get("nano")
            .and_then(|d| d["sliceSha256"].as_str()),
        Some(published_sha.as_str()),
        "updated join must announce the newly published nano descriptor"
    );
    assert_eq!(
        upd_mods
            .get("nano")
            .and_then(|d| d["displayName"].as_str()),
        Some("WS Reannounced Calico")
    );

    // 4. Confirm local hero (`nano`) via `ReportRoster` (fires `hero_confirmed_tx`) ->
    //    client must send `{"type": "hero_confirmed", "heroSlug": "nano"}` over the live WS!
    engine
        .handle_ui_command(UiCommand::ReportRoster {
            local_hero_slug: Some("nano".into()),
            players: vec![RosterPlayerReport {
                hero_slug: "nano".into(),
                player_name: "LocalCalico".into(),
                is_local: true,
                team: "ally".into(),
            }],
        })
        .unwrap();

    let (conn_confirm, msg_confirm) =
        tokio::time::timeout(Duration::from_secs(3), events_rx.recv())
            .await
            .expect("timed out waiting for hero_confirmed WS frame")
            .expect("event channel closed");
    assert_eq!(conn_confirm, 2);
    assert_eq!(msg_confirm["type"], "hero_confirmed");
    assert_eq!(msg_confirm["heroSlug"], "nano");

    // Clean cancellation sends `leave` and terminates session cleanly.
    let _ = cancel_tx.send(()).await;
    let (conn_leave, msg_leave) = tokio::time::timeout(Duration::from_secs(3), events_rx.recv())
        .await
        .expect("timed out waiting for leave frame on session cancel")
        .expect("event channel closed");
    assert_eq!(conn_leave, 2);
    assert_eq!(msg_leave["type"], "leave");

    tokio::time::timeout(Duration::from_secs(2), session_task)
        .await
        .expect("run_match_session did not exit cleanly after cancel")
        .unwrap();
    assert_eq!(srv_state.conn_counter.load(Ordering::SeqCst), 2);

    srv_handle.abort();
    engine.clear_crash_sentinel();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn late_peer_audio_concurrent_rotation_and_wraparound_never_mounts_wrong_gen() {
    let base = unique_temp_dir("concurrent_audio_rot");
    let stock = build_synthetic_stock_vpk(&base);
    let library = base.join("library");
    std::fs::create_dir_all(&library).unwrap();

    // Local player equips an `atlas` audio mod so we verify local audio survives every rotation + wraparound.
    let (local_atlas_vpk, _) = build_hero_audio_vpk_bytes("atlas", 2400);
    std::fs::write(library.join("local_atlas_sfx.vpk"), &local_atlas_vpk).unwrap();

    let settings = GlamourSettings {
        allow_stranger_uploads: true,
        allow_stranger_custom_skins: true,
        allow_stranger_custom_audio: true,
        vanilla_when_peer_unmodded: false,
        ..Default::default()
    };
    let engine = init_engine(&base, Arc::clone(&stock), Some(settings));
    let _ = engine.on_match_found("match_audio_rot_wrap".into());
    engine.on_map_loading("start");
    assert_eq!(engine.snapshot().sound_gen, 0);

    let peer_specs = [
        ("peer_nano", "nano", 3100i16),
        ("peer_chrono", "chrono", 3500i16),
        ("peer_inferno", "inferno", 3900i16),
        ("peer_forge", "forge", 4300i16),
    ];
    let mut peer_vpks: BTreeMap<&str, (Vec<u8>, String)> = BTreeMap::new();
    let mut room_peers = Vec::new();
    for (peer_id, slug, amp) in peer_specs {
        let (vpk, _) = build_hero_audio_vpk_bytes(slug, amp);
        let sha = sha256_hex(&vpk);
        let mut mods = BTreeMap::new();
        let mut desc = make_descriptor(
            slug,
            sha.clone(),
            "r2",
            &format!("Late Audio {slug}"),
            vpk.len() as u64,
            false,
            false,
        );
        desc.has_visuals = false;
        desc.has_audio = true;
        mods.insert(slug.to_string(), desc);
        room_peers.push(PeerStateWire {
            device_id: peer_id.to_string(),
            roster_heroes: vec![slug.to_string()],
            confirmed_hero: Some(slug.to_string()),
            mods,
        });
        peer_vpks.insert(slug, (vpk, sha));
    }

    let needed = engine.process_room_state(&room_peers, Instant::now() + Duration::from_secs(5));
    assert_eq!(needed.len(), 4);

    // Mount the first two late peer audio mods CONCURRENTLY to stress `sound_gen` rotation contention.
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let (nano_vpk, nano_sha) = peer_vpks.get("nano").unwrap().clone();
    let (chrono_vpk, chrono_sha) = peer_vpks.get("chrono").unwrap().clone();
    let eng_a = Arc::clone(&engine);
    let eng_b = Arc::clone(&engine);
    let bar_a = Arc::clone(&barrier);
    let bar_b = Arc::clone(&barrier);
    let t1 = std::thread::spawn(move || {
        bar_a.wait();
        eng_a
            .apply_downloaded_peer_mod("nano", &nano_sha, &nano_vpk)
            .expect("apply nano late audio")
    });
    let t2 = std::thread::spawn(move || {
        bar_b.wait();
        eng_b
            .apply_downloaded_peer_mod("chrono", &chrono_sha, &chrono_vpk)
            .expect("apply chrono late audio")
    });
    assert!(t1.join().unwrap(), "nano late audio mount must succeed");
    assert!(t2.join().unwrap(), "chrono late audio mount must succeed");
    assert_eq!(
        engine.snapshot().sound_gen,
        2,
        "two concurrent new audio mounts must each advance sound_gen"
    );

    // Mount two more late audio mods to wrap `sound_gen` around to r0.
    for slug in ["inferno", "forge"] {
        let (vpk, sha) = peer_vpks.get(slug).unwrap();
        assert!(
            engine
                .apply_downloaded_peer_mod(slug, sha, vpk)
                .expect("apply sequential late audio"),
            "late audio mount for {slug} must succeed"
        );
    }
    let final_gen = engine.snapshot().sound_gen;
    assert_eq!(
        final_gen, 0,
        "four late audio rotations must wrap cleanly around NUM_ROTATING_GENS"
    );

    // Every mounted hero (all 4 peers + local `atlas`) MUST have active audio on `r{final_gen}`!
    for slug in ["atlas", "nano", "chrono", "inferno", "forge"] {
        let plan = engine.sound_plans.get(slug).unwrap();
        let stem = plan
            .stock_to_slot_stem
            .get(&format!("sounds/abilities/{slug}/cast.vsnd"))
            .unwrap();
        let expected_slot = format!("sounds/glamour/{slug}/r{final_gen}/{stem}_c");
        assert!(
            engine.bank.has_active_file(slug, &expected_slot),
            "hero '{slug}' must have active audio populated at final rotated slot {expected_slot}"
        );
    }
    // Pure-audio late peer mounts must report status == "Loaded" and missed_window == false.
    let snap = engine.snapshot();
    for (_, slug, _) in peer_specs {
        let p = snap
            .match_state
            .peers
            .iter()
            .find(|p| p.hero_slug == slug)
            .unwrap();
        assert_eq!(p.status, "Loaded");
        assert!(!p.missed_window);
    }

    engine.clear_crash_sentinel();
    let _ = std::fs::remove_dir_all(&base);
}

fn build_hero_combined_vpk_bytes(slug: &str, variant: &str, amplitude: i16) -> Vec<u8> {
    let mdl_path = format!("models/heroes_staging/{slug}/{slug}.vmdl_c");
    let mat_path = format!("models/heroes_staging/{slug}/materials/{slug}_body.vmat_c");
    let snd_path = format!("sounds/abilities/{slug}/cast.vsnd_c");
    let mdl = make_model_bytes(slug, variant);
    let mat = make_material_bytes(slug, variant);
    let snd = make_pcm16_vsnd_bytes(amplitude);
    build_vpk_bytes(&[(&mdl_path, &mdl), (&mat_path, &mat), (&snd_path, &snd)])
}

fn build_hero_audio_vpk_with_trailing_marker(
    slug: &str,
    amplitude: i16,
    marker: &[u8],
) -> Vec<u8> {
    let snd_path = format!("sounds/abilities/{slug}/cast.vsnd_c");
    let mut snd = make_pcm16_vsnd_bytes(amplitude);
    let mut parsed = VrfResource::parse(&snd).unwrap();
    parsed.trailing_data.extend_from_slice(marker);
    snd = parsed.serialize().unwrap();
    build_vpk_bytes(&[(&snd_path, &snd)])
}

#[test]
fn missing_pack_ids_recover_without_enabling_default_slots_or_disabled_sharing() {
    let base = unique_temp_dir("updated_pack");
    let stock = build_synthetic_stock_vpk(&base);
    let library = base.join("library");
    std::fs::create_dir_all(&library).unwrap();
    let mut settings = GlamourSettings::default();
    for slug in ["atlas", "forge", "nano"] {
        let bytes = build_hero_combined_vpk_bytes(slug, "updated", 2400);
        std::fs::write(library.join(format!("{slug}.vpk")), bytes).unwrap();
        settings.local_selected_skin.insert(slug.into(), Some("old-skin".into()));
        settings.local_selected_audio.insert(slug.into(), Some("old-audio".into()));
    }
    settings.local_selected_audio.insert("forge".into(), None);
    settings.per_hero_share.insert("nano".into(), false);
    let engine = init_engine(&base, stock, Some(settings));
    let shared = engine.active_shareable_loadouts();
    assert!(shared["atlas"].skin.is_some() && shared["atlas"].audio.is_some());
    assert!(shared["forge"].skin.is_some() && shared["forge"].audio.is_none());
    assert!(!shared.contains_key("nano"));
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn confirmed_publisher_takes_over_a_waiting_model_read_without_exposing_vanilla() {
    use glamour_vfs::winfsp_fs::{WinFspFsState, WinFspNode};

    let base = unique_temp_dir("model_handoff");
    let engine = init_engine(&base, build_synthetic_stock_vpk(&base), Some(GlamourSettings {
        allow_stranger_custom_skins: true,
        ..Default::default()
    }));
    engine.on_match_found("model_handoff".into());
    let publisher = |id: &str, confirmed: bool, skin: &[u8]| PeerStateWire {
        device_id: id.into(),
        roster_heroes: vec!["forge".into()],
        confirmed_hero: confirmed.then(|| "forge".into()),
        mods: BTreeMap::from([("forge".into(), make_descriptor(
            "forge", sha256_hex(skin), "r2", id, skin.len() as u64, false, false,
        ))]),
    };
    let background = publisher("a", false, &build_hero_skin_vpk_bytes("forge", "pack"));
    let skin = build_hero_skin_vpk_bytes("forge", "engineer");
    let owner = publisher("b", true, &skin);
    let deadline = Instant::now() + Duration::from_secs(3);
    engine.process_room_state(std::slice::from_ref(&background), deadline);
    let old = engine.bank.current_sync_token("forge").unwrap();
    let idx = engine.bank.chunks.iter().position(|c| c.slug == "forge").unwrap();
    let root = "models/heroes_staging/forge/forge.vmdl_c";
    let offset = engine.bank.chunks[idx].slots.iter().find(|s| s.path == root).unwrap().offset;
    let bank = Arc::clone(&engine.bank);
    let read = std::thread::spawn(move || {
        let fs = WinFspFsState::new(bank);
        let mut bytes = vec![0; 4096];
        fs.read_node(WinFspNode::Chunk(idx), offset, &mut bytes).unwrap();
        bytes
    });
    while !engine.bank.has_waiting_visual_read("forge") {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    let next = engine.process_room_state(&[background, owner], deadline);
    assert_eq!(next[0].1, "b");
    assert_eq!(engine.bank.complete_hero_sync_if_token("forge", old), None);
    assert!(engine.bank.has_waiting_visual_read("forge"));
    assert!(engine.apply_downloaded_peer_mod("forge", &sha256_hex(&skin), &skin).unwrap());
    let bytes = read.join().unwrap();
    let state = engine.bank.active_hero_state("forge").unwrap();
    let model = &state.files[root];
    assert_eq!(&bytes[..model.len()], model.as_slice());
    assert!(!engine.snapshot().match_state.peers[0].missed_window);
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn previous_solo_badge_after_map_start_does_not_confirm_the_wrong_hero() {
    let base = unique_temp_dir("stale_badge");
    let engine = init_engine(&base, build_synthetic_stock_vpk(&base), None);
    let report = |slug: &str, multiplayer: bool| {
        let mut players = vec![RosterPlayerReport {
            hero_slug: slug.into(),
            player_name: "Local".into(),
            is_local: true,
            team: "ally".into(),
        }];
        if multiplayer {
            players.push(RosterPlayerReport {
                hero_slug: "atlas".into(),
                player_name: "Ally".into(),
                is_local: false,
                team: "ally".into(),
            });
        }
        engine.handle_ui_command(UiCommand::ReportRoster {
            local_hero_slug: Some(slug.into()),
            players,
        }).unwrap();
    };
    for pick in ["forge", "nano"] {
        engine.on_returned_to_hideout();
        report("nano", false);
        engine.on_match_found(pick.into());
        engine.on_map_loading("start");
        let mut confirmations = engine.subscribe_hero_confirmed();
        report("nano", false);
        assert_eq!(engine.local_hero_slug(), None);
        assert!(confirmations.try_recv().is_err());
        report(pick, pick == "nano");
        assert_eq!(engine.local_hero_slug().as_deref(), Some(pick));
        assert_eq!(confirmations.try_recv().unwrap(), pick);
        engine.on_match_ended();
    }
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn off_pick_confirmation_cannot_cancel_a_skin_download_over_a_local_pack() {
    let base = unique_temp_dir("broad_pack_waiting");
    let stock = build_synthetic_stock_vpk(&base);
    std::fs::create_dir_all(base.join("library")).unwrap();
    std::fs::write(
        base.join("library/no_cloth.vpk"),
        build_broad_skin_pack_vpk_bytes(TEST_HEROES, "pack"),
    ).unwrap();
    let engine = init_engine(&base, stock, Some(GlamourSettings {
        allow_stranger_custom_skins: true,
        allow_stranger_custom_audio: true,
        ..Default::default()
    }));
    let skin = build_hero_skin_vpk_bytes("forge", "engineer");
    let sha = sha256_hex(&skin);
    let mut desc = make_descriptor("forge", sha.clone(), "r2", "Engineer", skin.len() as u64, false, false);
    let (audio, _) = build_hero_audio_vpk_bytes("forge", 2700);
    desc.audio_layer = Some(AudioLayerDescriptor {
        slice_sha256: sha256_hex(&audio),
        byte_size: audio.len() as u64,
        source: "r2".into(),
        display_name: "Voice".into(),
        gb_mod_id: None,
        gb_file_id: None,
        download_url: None,
        nsfw: false,
        verified_sfw: false,
        report_count: None,
    });
    let mut peer = PeerStateWire {
        device_id: "publisher".into(),
        roster_heroes: vec!["forge".into()],
        confirmed_hero: None,
        mods: BTreeMap::from([("forge".into(), desc.clone())]),
    };
    engine.on_match_found("broad_pack".into());
    let deadline = Instant::now() + Duration::from_secs(3);
    assert_eq!(engine.process_room_state(std::slice::from_ref(&peer), deadline).len(), 1);
    let token = engine.bank.current_sync_token("forge").unwrap();
    peer.confirmed_hero = Some("atlas".into());
    assert!(engine.process_room_state(&[peer], deadline).is_empty());
    let plan = engine.peer_fetch_plan(engine.match_epoch(), Some("publisher"), "forge", &desc);
    assert!(plan.need_primary && plan.need_audio_layer);
    assert_eq!(engine.bank.current_sync_token("forge"), Some(token));
    assert!(engine.apply_downloaded_peer_mod("forge", &sha, &skin).unwrap());
    let root = "models/heroes_staging/forge/forge.vmdl_c";
    let state = engine.bank.active_hero_state("forge").unwrap();
    let bytes = read_bank_slot_bytes(&engine, "forge", root, state.files[root].len());
    assert!(bytes.windows(8).any(|part| part == b"engineer"));
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn late_topbar_preserves_local_model_on_first_read_then_releases_other_heroes() {
    use glamour_vfs::winfsp_fs::{WinFspFsState, WinFspNode};

    let base = unique_temp_dir("late_topbar");
    let stock = build_synthetic_stock_vpk(&base);
    std::fs::create_dir_all(base.join("library")).unwrap();
    std::fs::write(base.join("library/forge.vpk"), build_hero_skin_vpk_bytes("forge", "engineer")).unwrap();
    let engine = init_engine(&base, stock, Some(GlamourSettings {
        allow_stranger_custom_skins: true,
        allow_stranger_custom_audio: true,
        ..Default::default()
    }));
    let root = "models/heroes_staging/forge/forge.vmdl_c";
    let local = engine.bank.active_hero_state("forge").unwrap().files[root].clone();
    let idx = engine.bank.chunks.iter().position(|c| c.slug == "forge").unwrap();
    let slot = engine.bank.chunks[idx].slots.iter().find(|s| s.path == root).unwrap();
    let fs = WinFspFsState::new(Arc::clone(&engine.bank));
    let remote = build_hero_combined_vpk_bytes("forge", "other", 3400);
    let sha = sha256_hex(&remote);
    let mut desc = make_descriptor("forge", sha.clone(), "r2", "Other", remote.len() as u64, false, false);
    desc.has_audio = true;
    let mut publisher = PeerStateWire {
        device_id: "publisher".into(),
        roster_heroes: vec!["forge".into()],
        confirmed_hero: Some("atlas".into()),
        mods: BTreeMap::from([("forge".into(), desc)]),
    };
    for pick in ["forge", "nano"] {
        engine.on_match_found(pick.into());
        let deadline = Instant::now() + Duration::from_secs(3);
        assert_eq!(engine.process_room_state(std::slice::from_ref(&publisher), deadline).len(), 1);
        assert!(engine.apply_downloaded_peer_mod("forge", &sha, &remote).unwrap());
        let mut bytes = vec![0; local.len()];
        let payload = &mut bytes[slot.preload_len as usize..];
        assert_eq!(fs.read_node(WinFspNode::Chunk(idx), slot.offset, payload).unwrap(), payload.len());
        assert_eq!(bytes.as_slice(), local.as_slice());
        assert_eq!(read_bank_slot_bytes(&engine, "forge", root, local.len()), bytes);
        let material = "models/glamour/forge/r0/mat_00.vmat_c";
        let original = engine.bank.active_hero_state("forge").unwrap().files[material].clone();
        engine.handle_ui_command(UiCommand::ReportRoster {
            local_hero_slug: Some(format!("hero_{}", engine.catalog.heroes[pick].hero_id)),
            players: vec![],
        }).unwrap();
        assert_eq!(engine.local_hero_slug().as_deref(), Some(pick));
        let state = engine.bank.active_hero_state("forge").unwrap();
        assert_eq!(state.files[root] == local, pick == "forge");
        assert!(state.files.keys().any(|p| p.ends_with(".vsnd_c")));
        assert_eq!(engine.snapshot().match_state.peers[0].missed_window, pick != "forge");
        // Source 2 reads the model, then follows its material references in separate requests.
        let mat_slot = engine.bank.chunks[idx].slots.iter().find(|s| s.path == material).unwrap();
        let mut mat = vec![0; original.len()];
        fs.read_node(WinFspNode::Chunk(idx), mat_slot.offset, &mut mat).unwrap();
        assert_eq!(u16::from_le_bytes([mat[4], mat[5]]), 12, "invalid VRF header after pick={pick}");
        assert_eq!(mat.as_slice(), original.as_slice());
        assert_eq!(engine.bank.try_read_chunk_nonblocking(idx, mat_slot.offset, mat.len()).unwrap(), mat);
        let mut tail = vec![0; local.len() - 16];
        fs.read_node(WinFspNode::Chunk(idx), slot.offset + 16, &mut tail).unwrap();
        assert_eq!(tail, local[16..]);
        if pick != "forge" {
            engine.on_returned_to_hideout();
            engine.on_map_loading("start");
            let staged = &state.files[root];
            assert_eq!(read_bank_slot_bytes(&engine, "forge", root, staged.len()), staged.as_slice());
        }
        engine.on_match_ended();
        publisher.confirmed_hero = None;
    }
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn off_pick_audio_survives_confirmation_and_preserves_local_skin() {
    let base = unique_temp_dir("off_pick_audio");
    let stock = build_synthetic_stock_vpk(&base);
    let library = base.join("library");
    std::fs::create_dir_all(&library).unwrap();
    std::fs::write(library.join("nano.vpk"), build_hero_skin_vpk_bytes("nano", "local")).unwrap();
    let engine = init_engine(&base, stock, Some(GlamourSettings {
        allow_stranger_custom_audio: true,
        allow_stranger_custom_skins: true,
        ..Default::default()
    }));
    engine.on_match_found("off_pick".into());
    let (vpk, raw) = build_hero_audio_vpk_bytes("nano", 3200);
    let sha = sha256_hex(&vpk);
    let mut mods = BTreeMap::new();
    for &slug in &TEST_HEROES[..10] {
        mods.insert(slug.into(), make_descriptor(
            slug, sha256_hex(slug.as_bytes()), "r2", "Skin", 1234, false, false,
        ));
    }
    let mut audio = make_descriptor("nano", sha.clone(), "r2", "SFX", vpk.len() as u64, false, false);
    audio.has_audio = true;
    audio.has_visuals = false;
    mods.insert("nano".into(), audio);
    let mut publisher = PeerStateWire {
        device_id: "publisher".into(),
        roster_heroes: vec![],
        confirmed_hero: None,
        mods,
    };
    let deadline = Instant::now() + Duration::from_secs(3);
    publisher.roster_heroes = vec!["forge".into(), "atlas".into()];
    let queue = engine.process_room_state(std::slice::from_ref(&publisher), deadline);
    assert_eq!(queue.len(), 10);
    assert_eq!(queue[0].0, "forge");
    assert!(engine.apply_downloaded_peer_mod("nano", &sha, &vpk).unwrap());
    // A peer supplying only audio must not pin the local skin across a change
    // of the fallback preference, even while our own pick is still unknown.
    for vanilla in [true, false] {
        engine.handle_ui_command(UiCommand::UpdateSettings {
            patch: SettingsPatch {
                vanilla_when_peer_unmodded: Some(vanilla),
                ..Default::default()
            },
        }).unwrap();
        let state = engine.bank.active_hero_state("nano").unwrap();
        assert_eq!(state.files.keys().any(|k| k.ends_with(".vmdl_c")), !vanilla);
        assert!(state.files.keys().any(|k| k.ends_with(".vsnd_c")));
    }
    publisher.confirmed_hero = Some("atlas".into());
    engine.handle_ui_command(UiCommand::ReportRoster {
        local_hero_slug: Some("nano".into()),
        players: vec![RosterPlayerReport {
            hero_slug: "atlas".into(),
            player_name: "Publisher".into(),
            is_local: false,
            team: "ally".into(),
        }],
    }).unwrap();
    assert!(engine.process_room_state(std::slice::from_ref(&publisher), deadline).is_empty());
    let snapshot = engine.snapshot();
    assert_eq!(snapshot.match_state.peers.len(), 10);
    assert!(snapshot.match_state.peers.iter().all(|p| p.player_name == "Publisher"));
    let stem = &engine.sound_plans["nano"].stock_to_slot_stem["sounds/abilities/nano/cast.vsnd"];
    let slot = format!("sounds/glamour/nano/r{}/{stem}_c", snapshot.sound_gen);
    // CDR rewrites the resource header. Compare the actual PCM stream.
    let expected = VrfResource::parse(&raw).unwrap().trailing_data;
    use glamour_vfs::winfsp_fs::{WinFspFsState, WinFspNode};
    let fs = WinFspFsState::new(Arc::clone(&engine.bank));
    for generation in 0..4 {
        let path = format!("sounds/glamour/nano/r{generation}/{stem}_c");
        let header = read_bank_slot_bytes(&engine, "nano", &path, 4);
        let file_size = u32::from_le_bytes(header.try_into().unwrap()) as usize;
        let bytes = read_bank_slot_bytes(&engine, "nano", &path, file_size + expected.len());
        assert_eq!(VrfResource::parse(&bytes).unwrap().trailing_data, expected);
        let (idx, slot) = engine.bank.locate_slot("nano", &path).unwrap();
        let node = WinFspNode::Chunk(idx);
        let mut windows = vec![0; bytes.len()];
        let payload = &mut windows[slot.preload_len as usize..];
        assert_eq!(fs.read_node(node, slot.offset, payload).unwrap(), payload.len());
        assert_eq!(windows, bytes);
    }
    let (_, files) = engine.bank.active_hero_files("nano").unwrap();
    assert!(files.keys().any(|k| k.ends_with(".vmdl_c")));

    // A second publisher wins only their own hero, independent of room ordering.
    let mut rival = publisher.clone();
    rival.device_id = "rival".into();
    rival.confirmed_hero = Some("forge".into());
    let changed = engine.process_room_state(&[rival.clone(), publisher.clone()], deadline);
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].0, "forge");
    assert_eq!(changed[0].1, "rival");
    assert!(engine.process_room_state(&[publisher, rival], deadline).is_empty());
    engine.handle_ui_command(UiCommand::SetPeerOverride {
        peer_id: "rival".into(),
        hidden: Some(true),
        muted: None,
        trusted: None,
    }).unwrap();
    let switched = engine.snapshot();
    assert!(switched.match_state.peers.iter().any(|p| p.hero_slug == "forge" && p.peer_id == "publisher"));
    // A combined upload must still supply audio when our own skin takes priority.
    let combined = build_hero_combined_vpk_bytes("nano", "peer", 4200);
    let combined_sha = sha256_hex(&combined);
    let mut combo = make_descriptor("nano", combined_sha.clone(), "r2", "Combo", combined.len() as u64, false, false);
    combo.has_audio = true;
    let needed = engine.process_room_state(&[PeerStateWire {
        device_id: "publisher".into(),
        roster_heroes: vec![],
        confirmed_hero: Some("atlas".into()),
        mods: BTreeMap::from([("nano".into(), combo)]),
    }], deadline);
    assert_eq!(needed.len(), 1);
    assert!(engine.apply_downloaded_peer_mod("nano", &combined_sha, &combined).unwrap());
    let (_, mixed) = engine.bank.active_hero_files("nano").unwrap();
    let model = files.keys().find(|k| k.ends_with(".vmdl_c")).unwrap();
    assert_eq!(mixed.get(model), files.get(model));
    assert!(mixed.keys().any(|k| k.ends_with(".vsnd_c")));
    engine.process_room_state(&[], deadline);
    assert!(!engine.bank.has_active_file("nano", &slot));
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn granular_stranger_skin_vs_audio_policy_gates_independently() {
    let base = unique_temp_dir("granular_stranger");
    let stock = build_synthetic_stock_vpk(&base);
    let engine = init_engine(&base, Arc::clone(&stock), None);
    let _ = engine.on_match_found("match_granular_1".into());
    engine.on_map_loading("start");

    let skin_only_vpk = build_hero_skin_vpk_bytes("atlas", "stranger_skin");
    let skin_only_sha = sha256_hex(&skin_only_vpk);
    let mut skin_desc = make_descriptor(
        "atlas",
        skin_only_sha.clone(),
        "r2",
        "Stranger Skin",
        skin_only_vpk.len() as u64,
        false,
        false,
    );
    skin_desc.has_visuals = true;
    skin_desc.has_audio = false;

    let (audio_only_vpk, _) = build_hero_audio_vpk_bytes("nano", 3200);
    let audio_only_sha = sha256_hex(&audio_only_vpk);
    let mut audio_desc = make_descriptor(
        "nano",
        audio_only_sha.clone(),
        "r2",
        "Stranger Audio",
        audio_only_vpk.len() as u64,
        false,
        false,
    );
    audio_desc.has_visuals = false;
    audio_desc.has_audio = true;

    let combo_vpk = build_hero_combined_vpk_bytes("chrono", "stranger_combo", 3600);
    let combo_sha = sha256_hex(&combo_vpk);
    let mut combo_desc = make_descriptor(
        "chrono",
        combo_sha.clone(),
        "r2",
        "Stranger Combo",
        combo_vpk.len() as u64,
        false,
        false,
    );
    combo_desc.has_visuals = true;
    combo_desc.has_audio = true;

    let peers = vec![
        PeerStateWire {
            device_id: "peer_skin_only".into(),
            roster_heroes: vec!["atlas".into()],
            confirmed_hero: Some("atlas".into()),
            mods: BTreeMap::from([("atlas".into(), skin_desc)]),
        },
        PeerStateWire {
            device_id: "peer_audio_only".into(),
            roster_heroes: vec!["nano".into()],
            confirmed_hero: Some("nano".into()),
            mods: BTreeMap::from([("nano".into(), audio_desc)]),
        },
        PeerStateWire {
            device_id: "peer_combo".into(),
            roster_heroes: vec!["chrono".into()],
            confirmed_hero: Some("chrono".into()),
            mods: BTreeMap::from([("chrono".into(), combo_desc)]),
        },
    ];

    // 1. Default safe mode (both false) blocks all 3 custom R2 stranger mods.
    let initial = engine.process_room_state(&peers, Instant::now() + Duration::from_secs(5));
    assert!(initial.is_empty());
    let peer_card = |slug: &str| {
        engine
            .snapshot()
            .match_state
            .peers
            .into_iter()
            .find(|p| p.hero_slug == slug)
            .unwrap()
    };
    assert_eq!(peer_card("atlas").status, "Blocked: Unverified Upload");
    assert_eq!(peer_card("nano").status, "Blocked: Unverified Upload");
    assert_eq!(peer_card("chrono").status, "Blocked: Unverified Upload");

    // 2. Enable ONLY `allowStrangerCustomAudio = true` (skins remain false):
    //    `atlas` stays blocked; `nano` + `chrono` schedule download; `chrono` mounts AUDIO ONLY!
    let eff_audio = engine
        .handle_ui_command(UiCommand::UpdateSettings {
            patch: SettingsPatch {
                allow_stranger_custom_audio: Some(true),
                ..Default::default()
            },
        })
        .unwrap();
    let fetched_slugs: Vec<String> = eff_audio
        .into_vec()
        .into_iter()
        .flat_map(|e| match e {
            UiCommandEffect::FetchTrustedPeers(list) => {
                list.into_iter().map(|(s, _)| s).collect::<Vec<_>>()
            }
            _ => Vec::new(),
        })
        .collect();
    assert!(!fetched_slugs.contains(&"atlas".to_string()));
    assert!(fetched_slugs.contains(&"nano".to_string()));
    assert!(fetched_slugs.contains(&"chrono".to_string()));
    assert_eq!(peer_card("atlas").status, "Blocked: Unverified Upload");

    assert!(
        engine
            .apply_downloaded_peer_mod("nano", &audio_only_sha, &audio_only_vpk)
            .unwrap()
    );
    assert!(
        engine
            .apply_downloaded_peer_mod("chrono", &combo_sha, &combo_vpk)
            .unwrap()
    );
    assert_eq!(peer_card("nano").status, "Loaded");
    assert_eq!(peer_card("chrono").status, "Loaded");
    assert!(!peer_card("chrono").audio_pending_approval);

    let sg_audio_only = engine.snapshot().sound_gen;
    let (_, chrono_files) = engine
        .bank
        .active_hero_files("chrono")
        .expect("chrono audio must be mounted");
    assert!(
        chrono_files
            .keys()
            .any(|k| k.starts_with(&format!("sounds/glamour/chrono/r{sg_audio_only}/"))),
        "chrono modded audio must be mounted when allowStrangerCustomAudio=true"
    );
    assert!(
        !chrono_files.keys().any(|k| k.ends_with(".vmdl_c") || k.ends_with(".vmat_c")),
        "untrusted stranger visuals MUST NOT be mounted when allowStrangerCustomSkins=false, got {:?}",
        chrono_files.keys().collect::<Vec<_>>()
    );

    // 3. Flip to `allowStrangerCustomSkins = true, allowStrangerCustomAudio = false`:
    //    `atlas` schedules download; `nano` reverts to Blocked & unmounts; `chrono` switches to VISUALS ONLY + `audio_pending_approval == true`!
    let eff_skins = engine
        .handle_ui_command(UiCommand::UpdateSettings {
            patch: SettingsPatch {
                allow_stranger_custom_skins: Some(true),
                allow_stranger_custom_audio: Some(false),
                ..Default::default()
            },
        })
        .unwrap();
    let skin_fetched: Vec<String> = eff_skins
        .into_vec()
        .into_iter()
        .flat_map(|e| match e {
            UiCommandEffect::FetchTrustedPeers(list) => {
                list.into_iter().map(|(s, _)| s).collect::<Vec<_>>()
            }
            _ => Vec::new(),
        })
        .collect();
    assert_eq!(skin_fetched, vec!["atlas".to_string()]);
    assert_eq!(peer_card("nano").status, "Blocked: Unverified Upload");
    assert!(engine.bank.active_hero_files("nano").is_none());

    assert!(
        engine
            .apply_downloaded_peer_mod("atlas", &skin_only_sha, &skin_only_vpk)
            .unwrap()
    );
    assert_eq!(peer_card("atlas").status, "Loaded");
    assert_eq!(peer_card("chrono").status, "Loaded");
    assert!(
        peer_card("chrono").audio_pending_approval,
        "chrono combined R2 mod must flag audio_pending_approval when skins allowed & audio blocked"
    );
    let (_, chrono_vis_only) = engine
        .bank
        .active_hero_files("chrono")
        .expect("chrono visuals must be mounted");
    assert!(
        chrono_vis_only.keys().any(|k| k.ends_with(".vmdl_c")),
        "chrono visuals must mount when allowStrangerCustomSkins=true"
    );
    assert!(
        !chrono_vis_only.keys().any(|k| k.starts_with("sounds/")),
        "chrono untrusted audio must remain vanilla when allowStrangerCustomAudio=false"
    );

    engine.clear_crash_sentinel();
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn decoupled_gamebanana_skin_and_custom_audio_layer_e2e() {
    let base = unique_temp_dir("decoupled_gb_audio");
    let stock = build_synthetic_stock_vpk(&base);

    let skin_vpk = Arc::new(build_hero_skin_vpk_bytes("nano", "gb_calico_skin"));
    let skin_sha = sha256_hex(&skin_vpk);
    let cdr_marker = b"UNTRUSTED_DECOUPLED_AUDIO_CDR_MARKER";
    let audio_vpk = Arc::new(build_hero_audio_vpk_with_trailing_marker(
        "nano",
        3800,
        cdr_marker,
    ));
    let audio_sha = sha256_hex(&audio_vpk);

    let gb_hits = Arc::new(AtomicUsize::new(0));
    let r2_hits = Arc::new(AtomicUsize::new(0));

    let gb_skin = Arc::clone(&skin_vpk);
    let gb_hits_c = Arc::clone(&gb_hits);
    let gb_app = Router::new().route(
        "/mods/gb_calico.vpk",
        get(move || {
            let b = Arc::clone(&gb_skin);
            let h = Arc::clone(&gb_hits_c);
            async move {
                h.fetch_add(1, Ordering::SeqCst);
                (axum::http::StatusCode::OK, (*b).clone()).into_response()
            }
        }),
    );
    let gb_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let gb_origin = format!("http://{}", gb_listener.local_addr().unwrap());
    let gb_srv = tokio::spawn(async move {
        let _ = axum::serve(gb_listener, gb_app).await;
    });

    let r2_audio = Arc::clone(&audio_vpk);
    let r2_sha_expected = audio_sha.clone();
    let r2_hits_c = Arc::clone(&r2_hits);
    let r2_app = Router::new().route(
        "/v1/slices/{sha}",
        get(move |AxumPath(sha): AxumPath<String>| {
            let b = Arc::clone(&r2_audio);
            let exp = r2_sha_expected.clone();
            let h = Arc::clone(&r2_hits_c);
            async move {
                h.fetch_add(1, Ordering::SeqCst);
                if sha == exp {
                    (axum::http::StatusCode::OK, (*b).clone()).into_response()
                } else {
                    axum::http::StatusCode::NOT_FOUND.into_response()
                }
            }
        }),
    );
    let r2_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let r2_origin = format!("http://{}", r2_listener.local_addr().unwrap());
    let r2_srv = tokio::spawn(async move {
        let _ = axum::serve(r2_listener, r2_app).await;
    });

    // Receiver uses DEFAULT safe settings (`allow_stranger_custom_skins=false, allow_stranger_custom_audio=false`).
    let rx_settings = GlamourSettings {
        server_url: r2_origin.clone(),
        ..Default::default()
    };
    let engine = init_engine(&base, Arc::clone(&stock), Some(rx_settings));
    let client =
        SyncClient::with_loopback_gb_mirrors(Arc::clone(&engine), &[&gb_origin]).unwrap();

    let _ = engine.on_match_found("match_decoupled_1".into());
    engine.on_map_loading("start");

    let desc = HeroModDescriptor {
        hero_slug: "nano".into(),
        slice_sha256: skin_sha.clone(),
        source: "gamebanana".into(),
        gb_mod_id: Some(4242),
        gb_file_id: Some(9001),
        download_url: Some(format!("{gb_origin}/mods/gb_calico.vpk")),
        display_name: "Gothic Calico".into(),
        byte_size: skin_vpk.len() as u64,
        has_visuals: true,
        has_audio: true,
        nsfw: false,
        verified_sfw: true,
        audio_layer: Some(AudioLayerDescriptor {
            slice_sha256: audio_sha.clone(),
            source: "r2".into(),
            gb_mod_id: None,
            gb_file_id: None,
            download_url: Some(format!("/v1/slices/{audio_sha}")),
            display_name: "Custom Meow SFX".into(),
            byte_size: audio_vpk.len() as u64,
            nsfw: false,
            verified_sfw: false,
            report_count: Some(2),
        }),
        report_count: Some(1),
    };

    let needed = engine.process_room_state(
        &[PeerStateWire {
            device_id: "peer_decoupled_stranger".into(),
            roster_heroes: vec!["nano".into()],
            confirmed_hero: Some("nano".into()),
            mods: BTreeMap::from([("nano".into(), desc.clone())]),
        }],
        Instant::now() + Duration::from_secs(5),
    );
    assert_eq!(needed.len(), 1);

    // 1. Stranger auto-downloads ONLY the GameBanana skin (0 R2 requests!) and mounts visuals immediately.
    let skin_out = client
        .fetch_and_apply_peer_mod_result(&r2_origin, "nano", &desc)
        .await
        .expect("GameBanana skin must load immediately for stranger");
    assert_eq!(skin_out.applied_sha256, skin_sha);
    assert_eq!(gb_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        r2_hits.load(Ordering::SeqCst),
        0,
        "untrusted custom audioLayer must NOT be downloaded before approval"
    );

    let snap1 = engine.snapshot();
    let card1 = &snap1.match_state.peers[0];
    assert_eq!(card1.status, "Loaded");
    assert_eq!(card1.source, "gamebanana");
    assert!(card1.has_visuals);
    assert!(card1.has_audio);
    assert_eq!(card1.byte_size, skin_vpk.len() as u64);
    assert_eq!(card1.report_count, 3);
    assert!(card1.audio_pending_approval);
    assert_eq!(card1.audio_layer_name.as_deref(), Some("Custom Meow SFX"));
    assert_eq!(card1.audio_layer_bytes, Some(audio_vpk.len() as u64));

    let (_, files1) = engine
        .bank
        .active_hero_files("nano")
        .expect("GameBanana skin visuals must be mounted");
    assert!(files1.keys().any(|k| k.ends_with(".vmdl_c")));
    assert!(
        !files1.keys().any(|k| k.starts_with("sounds/")),
        "unapproved custom audioLayer must not mount before Trust"
    );
    let sg_before_trust = snap1.sound_gen;

    // 2. User trusts the peer mid-match -> queues FetchTrustedPeers, keeps visuals Loaded, downloads ONLY audioLayer!
    let trust_eff = engine
        .handle_ui_command(UiCommand::SetPeerOverride {
            peer_id: "peer_decoupled_stranger".into(),
            hidden: None,
            muted: None,
            trusted: Some(true),
        })
        .unwrap();
    let queued_audio = match trust_eff {
        UiCommandEffect::FetchTrustedPeers(list) => list,
        other => panic!("expected FetchTrustedPeers for decoupled audioLayer, got {other:?}"),
    };
    assert_eq!(queued_audio.len(), 1);
    assert_eq!(queued_audio[0].0, "nano");
    assert_eq!(engine.snapshot().match_state.peers[0].status, "Loaded");

    let audio_out = client
        .fetch_and_apply_peer_mod_result(&r2_origin, "nano", &queued_audio[0].1)
        .await
        .expect("trusted decoupled audioLayer must download and mount cleanly");
    assert_eq!(audio_out.applied_sha256, audio_sha);
    assert_eq!(
        gb_hits.load(Ordering::SeqCst),
        1,
        "GameBanana skin must NOT be re-downloaded when trusting audioLayer"
    );
    assert_eq!(r2_hits.load(Ordering::SeqCst), 1);
    assert!(
        engine.cached_blob_path(&audio_sha).is_file(),
        "verified decoupled audioLayer must be cached in blobs/<audio_sha>.vpk"
    );

    let snap2 = engine.snapshot();
    let card2 = &snap2.match_state.peers[0];
    assert_eq!(card2.status, "Loaded");
    assert!(card2.trusted);
    assert!(!card2.audio_pending_approval);
    let sg_after_trust = snap2.sound_gen;
    assert_ne!(
        sg_after_trust, sg_before_trust,
        "mounting decoupled audioLayer mid-match must rotate sound_gen"
    );

    // Both GameBanana skin visuals AND CDR-disarmed custom audio must be active together!
    let (_, files2) = engine
        .bank
        .active_hero_files("nano")
        .expect("nano must have both visuals and audio mounted");
    assert!(
        files2.keys().any(|k| k.ends_with(".vmdl_c")),
        "GameBanana skin visuals must remain intact after audioLayer mounts"
    );
    let plan = engine.sound_plans.get("nano").unwrap();
    let stem = plan
        .stock_to_slot_stem
        .get("sounds/abilities/nano/cast.vsnd")
        .unwrap();
    let audio_slot = format!("sounds/glamour/nano/r{sg_after_trust}/{stem}_c");
    assert!(
        engine.bank.has_active_file("nano", &audio_slot),
        "modded audio slot {audio_slot} must be served immediately"
    );
    let mounted_audio_bytes = read_bank_slot_bytes(&engine, "nano", &audio_slot, 64 * 1024);
    assert!(
        !mounted_audio_bytes
            .windows(cdr_marker.len())
            .any(|w| w == cdr_marker),
        "Audio CDR must strip untrusted trailing bytes from decoupled audioLayer"
    );

    // 3. Toggling Mute -> Unmute and Hide -> Unhide preserves decoupled visuals + audio!
    engine
        .handle_ui_command(UiCommand::SetPeerOverride {
            peer_id: "peer_decoupled_stranger".into(),
            hidden: None,
            muted: Some(true),
            trusted: None,
        })
        .unwrap();
    let sg_muted = engine.snapshot().sound_gen;
    let (_, files_muted) = engine.bank.active_hero_files("nano").unwrap();
    assert!(files_muted.keys().any(|k| k.ends_with(".vmdl_c")));
    assert!(
        !files_muted
            .keys()
            .any(|k| k.starts_with(&format!("sounds/glamour/nano/r{sg_muted}/")))
    );

    engine
        .handle_ui_command(UiCommand::SetPeerOverride {
            peer_id: "peer_decoupled_stranger".into(),
            hidden: None,
            muted: Some(false),
            trusted: None,
        })
        .unwrap();
    let sg_unmuted = engine.snapshot().sound_gen;
    let unmuted_slot = format!("sounds/glamour/nano/r{sg_unmuted}/{stem}_c");
    assert!(engine.bank.has_active_file("nano", &unmuted_slot));
    assert!(
        engine
            .bank
            .active_hero_files("nano")
            .unwrap()
            .1
            .keys()
            .any(|k| k.ends_with(".vmdl_c"))
    );

    // Hide -> Unhide triggers full `reapply_hero_effective_state` composing both cached VPKs.
    engine
        .handle_ui_command(UiCommand::SetPeerOverride {
            peer_id: "peer_decoupled_stranger".into(),
            hidden: Some(true),
            muted: None,
            trusted: None,
        })
        .unwrap();
    engine
        .handle_ui_command(UiCommand::SetPeerOverride {
            peer_id: "peer_decoupled_stranger".into(),
            hidden: Some(false),
            muted: None,
            trusted: None,
        })
        .unwrap();
    let sg_unhidden = engine.snapshot().sound_gen;
    let unhidden_slot = format!("sounds/glamour/nano/r{sg_unhidden}/{stem}_c");
    let (_, files_unhidden) = engine.bank.active_hero_files("nano").unwrap();
    assert!(files_unhidden.keys().any(|k| k.ends_with(".vmdl_c")));
    assert!(engine.bank.has_active_file("nano", &unhidden_slot));

    gb_srv.abort();
    r2_srv.abort();
    engine.clear_crash_sentinel();
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn blocked_skin_does_not_suppress_independent_audio_or_prevent_a_later_retry() {
    let base = unique_temp_dir("independent_publish");
    std::fs::create_dir_all(base.join("library")).unwrap();
    let skin = build_hero_skin_vpk_bytes("nano", "skin");
    let (audio, _) = build_hero_audio_vpk_bytes("nano", 3100);
    std::fs::write(base.join("library/skin.vpk"), &skin).unwrap();
    std::fs::write(base.join("library/sfx.vpk"), &audio).unwrap();
    let skin_sha = sha256_hex(&skin);
    let lookups = Arc::new(AtomicUsize::new(0));
    let sound_lookups = Arc::new(AtomicUsize::new(0));
    let requests = Arc::clone(&sound_lookups);
    let app = Router::new().route("/v1/resolve-hash", post(move |axum::Json(body): axum::Json<Value>| {
        let hash = body["sha256"].as_str().unwrap();
        let blocked = hash == skin_sha && lookups.fetch_add(1, Ordering::SeqCst) == 0;
        if hash != skin_sha {
            requests.fetch_add(1, Ordering::SeqCst);
        }
        async move {
            axum::Json(serde_json::json!({
                "found": true,
                "entry": { "source": "r2", "blocked": blocked, "nsfw": false, "verifiedSfw": false }
            }))
        }
    }));
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let engine = init_engine(&base, build_synthetic_stock_vpk(&base), Some(GlamourSettings {
        server_url: format!("http://{}", listener.local_addr().unwrap()),
        ..Default::default()
    }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = SyncClient::new(Arc::clone(&engine));
    client.sync_hero_loadout("nano").await;
    let (_, first) = engine.shareable_local_mods();
    let sound = first.get("nano").expect("independent sound pack must remain available");
    assert!(!sound.has_visuals && sound.has_audio);
    assert_eq!(sound.slice_sha256, sha256_hex(&audio));
    client.sync_hero_loadout("nano").await;
    let (_, second) = engine.shareable_local_mods();
    assert_eq!(second["nano"].slice_sha256, sha256_hex(&skin));
    assert_eq!(second["nano"].audio_layer.as_ref().unwrap().slice_sha256, sha256_hex(&audio));
    assert_eq!(sound_lookups.load(Ordering::SeqCst), 1, "the working layer must be reused");
    server.abort();
    let _ = std::fs::remove_dir_all(base);
}

#[tokio::test]
async fn decoupled_publishing_keeps_gamebanana_skin_and_uploads_audio_layer() {
    let base = unique_temp_dir("decoupled_publish");
    let stock = build_synthetic_stock_vpk(&base);
    let library = base.join("library");
    std::fs::create_dir_all(&library).unwrap();

    let mut skin_vpk = build_hero_skin_vpk_bytes("nano", "gb_skin_pub");
    skin_vpk.extend_from_slice(&[0; 8]); // Distinguish the original file from an exported slice.
    let skin_raw_sha = sha256_hex(&skin_vpk);
    let (audio_vpk, _) = build_hero_audio_vpk_bytes("nano", 3400);
    std::fs::write(library.join("01_gb_skin.vpk"), &skin_vpk).unwrap();
    let audio_slice_sha = sha256_hex(&audio_vpk);
    // Sparse padding simulates an indexed pack too large for peers to download.
    let pack_path = library.join("02_custom_audio.vpk");
    std::fs::write(&pack_path, &audio_vpk).unwrap();
    std::fs::File::options().write(true).open(pack_path).unwrap()
        .set_len(200 * 1024 * 1024).unwrap();

    let uploaded_headers: Arc<Mutex<Vec<(String, String, String)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let slice_sha_for_srv = audio_slice_sha.clone();
    let uploaded_for_srv = Arc::clone(&uploaded_headers);
    let first_lookup = Arc::new(AtomicUsize::new(0));

    let app = Router::new()
        .route(
            "/v1/resolve-hash",
            post(move |axum::Json(body): axum::Json<Value>| {
                let slice_sha = slice_sha_for_srv.clone();
                let first = first_lookup.fetch_add(1, Ordering::SeqCst) == 0;
                async move {
                    if first {
                        return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                    let sha = body
                        .get("sha256")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    if sha != slice_sha {
                        axum::Json(serde_json::json!({
                            "found": true,
                            "entry": {
                                "source": "gamebanana",
                                "gbModId": 7777,
                                "gbFileId": 8888,
                                "downloadUrl": "https://files.gamebanana.com/mods/gb_skin_pub.vpk",
                                "nsfw": false,
                                "verifiedSfw": true,
                                "blocked": false
                            }
                        })).into_response()
                    } else {
                        axum::Json(serde_json::json!({ "found": false })).into_response()
                    }
                }
            }),
        )
        .route(
            "/v1/slices/{sha}",
            put(
                move |AxumPath(sha): AxumPath<String>, headers: axum::http::HeaderMap| {
                    let rec = Arc::clone(&uploaded_for_srv);
                    async move {
                        let has_vis = headers
                            .get("x-glamour-has-visuals")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string();
                        let has_aud = headers
                            .get("x-glamour-has-audio")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string();
                        rec.lock().unwrap().push((sha.clone(), has_vis, has_aud));
                        axum::Json(serde_json::json!({
                            "deduplicated": false,
                            "entry": {
                                "source": "r2",
                                "downloadUrl": format!("/v1/slices/{sha}"),
                                "nsfw": false,
                                "verifiedSfw": false,
                                "blocked": false
                            }
                        }))
                    }
                },
            ),
        );

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let srv_url = format!("http://{}", listener.local_addr().unwrap());
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let settings = GlamourSettings {
        server_url: srv_url.clone(),
        ..Default::default()
    };
    let engine = init_engine(&base, Arc::clone(&stock), Some(settings));
    let client = SyncClient::new(Arc::clone(&engine));

    // Confirm both skin and audio are active as separate local mods on `nano`.
    let loadouts = engine.active_shareable_loadouts();
    let nano_loadout = loadouts.get("nano").expect("nano loadout must exist");
    let skin_mod = nano_loadout.skin.as_ref().expect("skin active");
    let audio_mod = nano_loadout.audio.as_ref().expect("audio active");
    assert_ne!(skin_mod.id, audio_mod.id);

    client.sync_hero_loadout("nano").await;

    let (_roster, published) = engine.shareable_local_mods();
    let pub_desc = published
        .get("nano")
        .expect("nano decoupled descriptor must be published");
    assert_eq!(pub_desc.source, "gamebanana");
    assert_eq!(pub_desc.slice_sha256, skin_raw_sha);
    assert_eq!(pub_desc.gb_mod_id, Some(7777));
    assert_eq!(pub_desc.gb_file_id, Some(8888));
    assert!(pub_desc.has_visuals);
    assert!(pub_desc.has_audio);

    let al = pub_desc
        .audio_layer
        .as_ref()
        .expect("decoupled audio_layer must be populated");
    assert_eq!(al.source, "r2");
    assert!(!al.verified_sfw);

    assert_eq!(al.slice_sha256, audio_slice_sha);
    assert_eq!(al.byte_size, audio_vpk.len() as u64);

    engine.select_local_mod_slot("nano", None, Some("skin")).unwrap();
    client.sync_hero_loadout("nano").await;
    let (_, standalone) = engine.shareable_local_mods();
    assert_eq!(standalone["nano"].slice_sha256, audio_slice_sha);
    assert!(standalone["nano"].has_audio);
    assert!(!standalone["nano"].has_visuals);

    let uploads = uploaded_headers.lock().unwrap();
    assert_eq!(uploads.len(), 2, "both paths must upload the hero audio slice");
    assert_eq!(uploads[0].0, al.slice_sha256);
    assert_eq!(uploads[0].1, "false", "audio_layer upload must have has_visuals=false");
    assert_eq!(uploads[0].2, "true", "audio_layer upload must have has_audio=true");

    srv.abort();
    engine.clear_crash_sentinel();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn local_pick_releases_the_model_while_combined_peer_audio_is_downloading() {
    let base = unique_temp_dir("local_pick_during_download");
    std::fs::create_dir_all(base.join("library")).unwrap();
    std::fs::write(base.join("library/nano.vpk"), build_hero_skin_vpk_bytes("nano", "local")).unwrap();
    let engine = init_engine(&base, build_synthetic_stock_vpk(&base), Some(GlamourSettings {
        allow_stranger_custom_skins: true,
        allow_stranger_custom_audio: true,
        ..Default::default()
    }));
    let remote = build_hero_combined_vpk_bytes("nano", "other", 3100);
    let sha = sha256_hex(&remote);
    let mut desc = make_descriptor("nano", sha.clone(), "r2", "Both", remote.len() as u64, false, false);
    desc.has_audio = true;
    let room = [PeerStateWire {
        device_id: "publisher".into(),
        roster_heroes: vec![],
        confirmed_hero: Some("forge".into()),
        mods: BTreeMap::from([("nano".into(), desc)]),
    }];
    let report = |slug: &str| engine.handle_ui_command(UiCommand::ReportRoster {
        local_hero_slug: Some(slug.into()),
        players: vec![],
    }).unwrap();
    engine.on_match_found("switch".into());
    report("atlas");
    let deadline = Instant::now() + Duration::from_secs(3);
    assert_eq!(engine.process_room_state(&room, deadline).len(), 1);
    assert!(engine.bank.is_hero_syncing("nano"));
    report("nano");
    assert!(!engine.bank.is_hero_syncing("nano"), "the pending peer now supplies only audio");
    assert!(engine.process_room_state(&room, deadline).is_empty());
    assert!(engine.apply_downloaded_peer_mod("nano", &sha, &remote).unwrap());
    let (_, files) = engine.bank.active_hero_files("nano").unwrap();
    let root = "models/heroes_staging/nano/nano.vmdl_c";
    assert!(files[root].windows(5).any(|p| p == b"local"));
    assert!(files.keys().any(|p| p.ends_with(".vsnd_c")));
    let _ = std::fs::remove_dir_all(base);
}

fn split_nano_peer() -> (PeerStateWire, Vec<u8>, Vec<u8>) {
    let skin = build_hero_skin_vpk_bytes("nano", "remote");
    let (audio, _) = build_hero_audio_vpk_bytes("nano", 3100);
    let mut desc = make_descriptor("nano", sha256_hex(&skin), "r2", "Skin", skin.len() as u64, false, false);
    desc.has_audio = true;
    desc.audio_layer = Some(AudioLayerDescriptor {
        slice_sha256: sha256_hex(&audio),
        source: "r2".into(),
        gb_mod_id: None,
        gb_file_id: None,
        download_url: None,
        display_name: "Voice".into(),
        byte_size: audio.len() as u64,
        nsfw: false,
        verified_sfw: false,
        report_count: None,
    });
    let peer = PeerStateWire {
        device_id: "publisher".into(),
        roster_heroes: vec![],
        confirmed_hero: Some("nano".into()),
        mods: BTreeMap::from([("nano".into(), desc)]),
    };
    (peer, skin, audio)
}

#[tokio::test]
async fn transient_slice_failures_retry_without_losing_either_layer() {
    let base = unique_temp_dir("retry_layers");
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let server_url = format!("http://{}", listener.local_addr().unwrap());
    let engine = init_engine(&base, build_synthetic_stock_vpk(&base), Some(GlamourSettings {
        server_url: server_url.clone(),
        allow_stranger_custom_skins: true,
        allow_stranger_custom_audio: true,
        ..Default::default()
    }));
    let (peer, skin, audio) = split_nano_peer();
    let calls = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
    let counter = Arc::clone(&calls);
    let app = Router::new().route("/v1/slices/{hash}", get(move |AxumPath(hash): AxumPath<String>| {
        let is_skin = hash == sha256_hex(&skin);
        let bytes = if is_skin { skin.clone() } else { audio.clone() };
        let first = counter[usize::from(!is_skin)].fetch_add(1, Ordering::Relaxed) == 0;
        async move {
            if first && is_skin {
                return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            if first {
                let interrupted = futures_util::stream::once(async move { Ok(bytes[..32].to_vec()) })
                    .chain(futures_util::stream::once(async {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset))
                    }));
                return axum::body::Body::from_stream(interrupted).into_response();
            }
            bytes.into_response()
        }
    }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = SyncClient::new(Arc::clone(&engine));
    let room = [peer];
    engine.on_match_found("transient".into());
    let deadline = Instant::now() + Duration::from_secs(3);
    assert_eq!(engine.process_room_state(&room, deadline).len(), 1);
    client.fetch_and_apply_peer_mod_result(&server_url, "nano", &room[0].mods["nano"]).await.unwrap();
    assert_eq!(calls.each_ref().map(|n| n.load(Ordering::Relaxed)), [2, 2]);
    let (_, files) = engine.bank.active_hero_files("nano").unwrap();
    assert!(files.keys().any(|p| p.ends_with(".vmdl_c")));
    assert!(files.keys().any(|p| p.ends_with(".vsnd_c")));
    assert!(engine.process_room_state(&room, deadline).is_empty());
    server.abort();
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn repeated_room_updates_do_not_rotate_audio_for_a_cached_local_skin() {
    let base = unique_temp_dir("stable_cached_skin");
    std::fs::create_dir_all(base.join("library")).unwrap();
    std::fs::write(base.join("library/nano.vpk"), build_hero_combined_vpk_bytes("nano", "local", 2200)).unwrap();
    let engine = init_engine(&base, build_synthetic_stock_vpk(&base), Some(GlamourSettings {
        allow_stranger_custom_skins: true,
        ..Default::default()
    }));
    let (mut peer, skin, _) = split_nano_peer();
    peer.confirmed_hero = None;
    let desc = peer.mods.get_mut("nano").unwrap();
    desc.audio_layer = None;
    desc.has_audio = false;
    let room = [peer];
    engine.on_match_found("cached_skin".into());
    let deadline = Instant::now() + Duration::from_secs(3);
    assert_eq!(engine.process_room_state(&room, deadline).len(), 1);
    assert!(engine.apply_downloaded_peer_mod("nano", &sha256_hex(&skin), &skin).unwrap());
    let before = engine.snapshot();
    assert_eq!(before.match_state.peers[0].status, "Prefer Local");
    assert!(engine.process_room_state(&room, deadline).is_empty());
    assert_eq!(engine.snapshot().sound_gen, before.sound_gen);
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn split_peer_reports_only_the_layers_eligible_for_the_current_pick() {
    let base = unique_temp_dir("split_late_pick");
    std::fs::create_dir_all(base.join("library")).unwrap();
    std::fs::write(base.join("library/nano.vpk"), build_hero_skin_vpk_bytes("nano", "local")).unwrap();
    let engine = init_engine(&base, build_synthetic_stock_vpk(&base), Some(GlamourSettings {
        allow_stranger_custom_skins: true,
        allow_stranger_custom_audio: true,
        ..Default::default()
    }));
    let (mut peer, skin, audio) = split_nano_peer();
    peer.confirmed_hero = None;
    let room = [peer];
    let report = |slug: &str| engine.handle_ui_command(UiCommand::ReportRoster {
        local_hero_slug: Some(slug.into()),
        players: vec![],
    }).unwrap();
    engine.on_match_found("split_pick".into());
    engine.on_map_loading("start");
    let deadline = Instant::now() + Duration::from_secs(3);
    assert_eq!(engine.process_room_state(&room, deadline).len(), 1);
    assert!(engine.apply_downloaded_peer_mod("nano", &sha256_hex(&skin), &skin).unwrap());
    let root = "models/heroes_staging/nano/nano.vmdl_c";
    let bytes = read_bank_slot_bytes(&engine, "nano", root, 128);
    assert!(!bytes.is_empty());
    let wait = &engine.snapshot().match_state.peers[0];
    assert_eq!(wait.status, "Prefer Local");
    assert_eq!(wait.audio_status.as_deref(), Some("Downloading"));
    report("atlas");
    assert!(engine.snapshot().match_state.peers[0].missed_window);
    assert!(engine.apply_downloaded_peer_audio_layer("nano", &sha256_hex(&audio), &audio).unwrap());
    report("nano");
    assert!(engine.process_room_state(&room, deadline).is_empty());
    let current = &engine.snapshot().match_state.peers[0];
    assert_eq!(current.audio_status.as_deref(), Some("Loaded"));
    assert!(!current.missed_window, "the peer now supplies only audio");
    assert_eq!(current.status, "Loaded");
    let (_, files) = engine.bank.active_hero_files("nano").unwrap();
    assert!(files[root].windows(5).any(|p| p == b"local"));
    assert!(files.keys().any(|p| p.ends_with(".vsnd_c")));
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn blocked_audio_is_visible_without_quarantining_the_working_skin() {
    let base = unique_temp_dir("blocked_audio");
    let (peer, skin, audio) = split_nano_peer();
    let skin_hash = sha256_hex(&skin);
    let audio_hash = sha256_hex(&audio);
    let mut settings = GlamourSettings {
        allow_stranger_custom_skins: true,
        allow_stranger_custom_audio: true,
        ..Default::default()
    };
    settings.quarantined_hashes.insert(audio_hash.clone());
    let engine = init_engine(&base, build_synthetic_stock_vpk(&base), Some(settings));
    engine.on_match_found("blocked_audio".into());
    let deadline = Instant::now() + Duration::from_secs(3);
    let room = [peer];
    assert_eq!(engine.process_room_state(&room, deadline).len(), 1);
    assert!(engine.apply_downloaded_peer_mod("nano", &skin_hash, &skin).unwrap());
    let card = &engine.snapshot().match_state.peers[0];
    assert_eq!(card.status, "Loaded");
    assert_eq!(card.audio_status.as_deref(), Some("Blocked: Crash Quarantine"));
    let sentinel = base.join("cache/active_peers.json");
    let mounted = || serde_json::from_slice::<Vec<String>>(&std::fs::read(&sentinel).unwrap()).unwrap();
    assert_eq!(mounted(), std::slice::from_ref(&skin_hash));
    let action = engine.handle_ui_command(UiCommand::UnquarantineHash {
        hash: Some(audio_hash.clone()),
    }).unwrap();
    assert!(matches!(action, UiCommandEffect::FetchTrustedPeers(_)));
    assert!(engine.apply_downloaded_peer_audio_layer("nano", &audio_hash, &audio).unwrap());
    assert!(mounted().contains(&audio_hash));
    engine.handle_ui_command(UiCommand::SetPeerOverride {
        peer_id: "publisher".into(),
        hidden: None,
        muted: Some(true),
        trusted: None,
    }).unwrap();
    assert_eq!(mounted(), [skin_hash]);
    // A local cache problem must not permanently block a valid remote layer.
    std::fs::write(engine.cached_blob_path(&audio_hash), build_hero_audio_vpk_bytes("nano", 1000).0).unwrap();
    engine.handle_ui_command(UiCommand::SetPeerOverride {
        peer_id: "publisher".into(),
        hidden: None,
        muted: Some(false),
        trusted: None,
    }).unwrap();
    let state = engine.bank.active_hero_state("nano").unwrap();
    assert!(state.files.keys().any(|k| k.ends_with(".vmdl_c")));
    assert!(!state.files.keys().any(|k| k.ends_with(".vsnd_c")));
    assert_eq!(engine.process_room_state(&room, deadline).len(), 1);
    let plan = engine.peer_fetch_plan(engine.match_epoch(), Some("publisher"), "nano", &room[0].mods["nano"]);
    assert!(plan.need_audio_layer && !plan.need_primary);
    assert!(engine.process_room_state(&room, deadline).is_empty());
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn queued_peer_layers_resume_after_muting_or_disabling_before_download() {
    let base = unique_temp_dir("resume_layers");
    let engine = init_engine(&base, build_synthetic_stock_vpk(&base), Some(GlamourSettings {
        allow_stranger_custom_skins: true,
        allow_stranger_custom_audio: true,
        ..Default::default()
    }));
    let (peer, skin, audio) = split_nano_peer();
    let room = [peer];
    let desc = &room[0].mods["nano"];
    let mute = |muted| UiCommand::SetPeerOverride {
        peer_id: "publisher".into(),
        hidden: None,
        trusted: None,
        muted: Some(muted),
    };
    let toggle = |enabled| UiCommand::UpdateSettings {
        patch: SettingsPatch { enabled: Some(enabled), ..Default::default() },
    };
    for (pause, resume, load_skin_first) in [
        (mute(true), mute(false), true),
        (toggle(false), toggle(true), false),
    ] {
        engine.on_match_found("resume".into());
        let deadline = Instant::now() + Duration::from_secs(3);
        assert_eq!(engine.process_room_state(&room, deadline).len(), 1);
        if load_skin_first {
            assert!(engine.apply_downloaded_peer_mod("nano", &desc.slice_sha256, &skin).unwrap());
        }
        engine.handle_ui_command(pause).unwrap();
        let plan = || engine.peer_fetch_plan(engine.match_epoch(), Some("publisher"), "nano", desc);
        assert!(!plan().need_audio_layer);
        // The worker checks the plan after the primary completes and skips paused layers.
        let effects = engine.handle_ui_command(resume).unwrap().into_vec();
        assert!(effects.iter().any(|e| matches!(e, UiCommandEffect::FetchTrustedPeers(v) if v.len() == 1)),
            "resuming must queue skipped layers exactly once: {effects:?}");
        assert!(engine.process_room_state(&room, deadline).is_empty());
        assert!(plan().need_audio_layer);
        assert_eq!(plan().need_primary, !load_skin_first);
        if !load_skin_first {
            assert!(engine.apply_downloaded_peer_mod("nano", &desc.slice_sha256, &skin).unwrap());
        }
        assert!(engine.apply_downloaded_peer_audio_layer("nano", &sha256_hex(&audio), &audio).unwrap());
        let (_, files) = engine.bank.active_hero_files("nano").unwrap();
        assert!(files.keys().any(|p| p.ends_with(".vmdl_c")));
        assert!(files.keys().any(|p| p.ends_with(".vsnd_c")));
        engine.on_match_ended();
    }
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn freeing_local_slots_requests_missing_peer_layers_without_a_room_update() {
    let base = unique_temp_dir("free_local_slots");
    let stock = build_synthetic_stock_vpk(&base);
    let library = base.join("library");
    std::fs::create_dir_all(&library).unwrap();
    std::fs::write(library.join("local.vpk"), build_hero_combined_vpk_bytes("nano", "local", 1100)).unwrap();
    let engine = init_engine(&base, stock, Some(GlamourSettings {
        allow_stranger_custom_skins: true,
        allow_stranger_custom_audio: true,
        ..Default::default()
    }));
    engine.on_match_found("free_slots".into());
    engine.handle_ui_command(UiCommand::ReportRoster {
        local_hero_slug: Some("nano".into()),
        players: vec![],
    }).unwrap();
    let (audio, _) = build_hero_audio_vpk_bytes("nano", 3500);
    let skin = build_hero_skin_vpk_bytes("nano", "remote");
    let mut desc = make_descriptor("nano", sha256_hex(&skin), "r2", "Skin", skin.len() as u64, false, false);
    desc.has_audio = true;
    desc.audio_layer = Some(AudioLayerDescriptor {
        slice_sha256: sha256_hex(&audio),
        source: "r2".into(),
        gb_mod_id: None,
        gb_file_id: None,
        download_url: None,
        display_name: "Audio".into(),
        byte_size: audio.len() as u64,
        nsfw: false,
        verified_sfw: false,
        report_count: None,
    });
    let room = [PeerStateWire {
        device_id: "publisher".into(),
        roster_heroes: vec![],
        confirmed_hero: Some("atlas".into()),
        mods: BTreeMap::from([("nano".into(), desc.clone())]),
    }];
    let deadline = Instant::now() + Duration::from_secs(3);
    assert!(engine.process_room_state(&room, deadline).is_empty());
    for slot in ["audio", "skin"] {
        let effects = engine.handle_ui_command(UiCommand::SelectLocalMod {
            hero_slug: "nano".into(),
            mod_id: None,
            slot: Some(slot.into()),
        }).unwrap().into_vec();
        assert!(effects.iter().any(|e| matches!(e, UiCommandEffect::SyncHeroLoadout(_))));
        assert!(effects.iter().any(|e| matches!(e, UiCommandEffect::FetchTrustedPeers(v) if v.len() == 1)),
            "freeing {slot} must schedule a peer fetch");
        assert!(engine.process_room_state(&room, deadline).is_empty());
        let plan = engine.peer_fetch_plan(engine.match_epoch(), Some("publisher"), "nano", &desc);
        assert_eq!(plan.need_primary, slot == "skin");
        assert_eq!(plan.need_audio_layer, slot == "audio");
        if slot == "audio" {
            assert!(engine.apply_downloaded_peer_audio_layer("nano", &sha256_hex(&audio), &audio).unwrap());
        } else {
            assert!(engine.apply_downloaded_peer_mod("nano", &sha256_hex(&skin), &skin).unwrap());
        }
    }
    let (_, files) = engine.bank.active_hero_files("nano").unwrap();
    assert!(files.keys().any(|k| k.ends_with(".vsnd_c")));
    assert!(files.keys().any(|k| k.ends_with(".vmdl_c")));
    engine.set_mount_mode("direct");
    assert_eq!(engine.snapshot().match_state.peers[0].audio_status.as_deref(), Some("Static Mode (Needs WinFsp)"));
    let _ = std::fs::remove_dir_all(base);
}

#[tokio::test]
async fn decoupled_audio_first_survives_primary_mount_and_preserves_generation_on_match_end() {
    let base = unique_temp_dir("decoupled_audio_first_race");
    let stock = build_synthetic_stock_vpk(&base);

    let skin_vpk = build_hero_skin_vpk_bytes("nano", "skin_arrives_second");
    let skin_sha = sha256_hex(&skin_vpk);
    let audio_vpk = build_hero_audio_vpk_with_trailing_marker("nano", 3800, b"MARKER");
    let audio_sha = sha256_hex(&audio_vpk);

    let rx_settings = GlamourSettings {
        allow_stranger_custom_skins: true,
        allow_stranger_custom_audio: true,
        allow_stranger_uploads: true,
        ..Default::default()
    };
    let engine = init_engine(&base, Arc::clone(&stock), Some(rx_settings));

    // Match 1: decoupled audio_layer finishes BEFORE primary skin -> primary skin mount must
    // preserve the already-mounted audio atomically (no vanilla-audio gap).
    let _ = engine.on_match_found("match_audio_first_1".into());
    let epoch1 = engine.match_epoch();
    engine.on_map_loading("start");
    let desc = HeroModDescriptor {
        hero_slug: "nano".into(),
        slice_sha256: skin_sha.clone(),
        source: "gamebanana".into(),
        gb_mod_id: Some(7701),
        gb_file_id: Some(8801),
        download_url: Some("https://files.gamebanana.com/mods/skin.vpk".into()),
        display_name: "Skin Second".into(),
        byte_size: skin_vpk.len() as u64,
        has_visuals: true,
        has_audio: true,
        nsfw: false,
        verified_sfw: true,
        audio_layer: Some(AudioLayerDescriptor {
            slice_sha256: audio_sha.clone(),
            source: "r2".into(),
            gb_mod_id: None,
            gb_file_id: None,
            download_url: Some(format!("/v1/slices/{audio_sha}")),
            display_name: "Audio First".into(),
            byte_size: audio_vpk.len() as u64,
            nsfw: false,
            verified_sfw: false,
            report_count: None,
        }),
        report_count: None,
    };
    let mut mods = BTreeMap::new();
    mods.insert("nano".into(), desc.clone());
    let _ = engine.process_room_state(
        &[PeerStateWire {
            device_id: "peer_audio_first".into(),
            roster_heroes: vec!["nano".into()],
            confirmed_hero: Some("nano".into()),
            mods: mods.clone(),
        }],
        Instant::now() + Duration::from_secs(3),
    );

    // Mount audio_layer FIRST, then primary skin SECOND.
    let audio_ok = engine
        .apply_downloaded_peer_audio_layer_for_epoch(
            epoch1,
            Some("peer_audio_first"),
            Some(&skin_sha),
            "nano",
            &audio_sha,
            &audio_vpk,
        )
        .unwrap();
    assert!(audio_ok);
    let sg_after_audio = engine.snapshot().sound_gen;
    let plan = engine.sound_plans.get("nano").unwrap();
    let stem = plan
        .stock_to_slot_stem
        .get("sounds/abilities/nano/cast.vsnd")
        .unwrap();
    let audio_slot = format!("sounds/glamour/nano/r{sg_after_audio}/{stem}_c");
    assert!(engine.bank.has_active_file("nano", &audio_slot));

    let skin_ok = engine
        .apply_downloaded_peer_mod_for_epoch(
            epoch1,
            Some("peer_audio_first"),
            Some(&skin_sha),
            "nano",
            &skin_sha,
            &skin_vpk,
        )
        .unwrap();
    assert!(skin_ok);
    let (_, mounted_files) = engine.bank.active_hero_files("nano").unwrap();
    assert!(mounted_files.keys().any(|k| k.ends_with(".vmdl_c")));
    assert!(
        engine.bank.has_active_file("nano", &audio_slot),
        "primary skin mount must atomically preserve already-mounted decoupled audio_layer"
    );

    // Switching just the audio must invalidate a late result for the previous layer.
    let mut replacement = desc.clone();
    let (next_bytes, _) = build_hero_audio_vpk_bytes("nano", 2600);
    let next_sha = sha256_hex(&next_bytes);
    replacement.audio_layer.as_mut().unwrap().slice_sha256 = next_sha.clone();
    let next = engine.process_room_state(
        &[PeerStateWire {
            device_id: "peer_audio_first".into(),
            roster_heroes: vec!["nano".into()],
            confirmed_hero: Some("nano".into()),
            mods: BTreeMap::from([("nano".into(), replacement)]),
        }],
        Instant::now() + Duration::from_secs(3),
    );
    assert_eq!(next.len(), 1);
    assert!(!engine.apply_downloaded_peer_audio_layer("nano", &audio_sha, &audio_vpk).unwrap());
    engine.mark_peer_audio_download_failed_for_epoch(
        epoch1, Some("peer_audio_first"), Some(&skin_sha), "nano", &audio_sha, "Download error",
    );
    assert_eq!(engine.snapshot().match_state.peers[0].audio_status.as_deref(), Some("Downloading"));
    assert!(engine.apply_downloaded_peer_audio_layer("nano", &next_sha, &next_bytes).unwrap());
    assert_eq!(engine.snapshot().match_state.peers[0].audio_status.as_deref(), Some("Loaded"));

    // Match 2: decoupled audio_layer mounts first, then primary skin FAILS ->
    // A failed primary skin must preserve the mounted audio layer.
    engine.on_match_ended();
    let _ = engine.on_match_found("match_audio_first_2".into());
    let epoch2 = engine.match_epoch();
    engine.on_map_loading("start");
    let _ = engine.process_room_state(
        &[PeerStateWire {
            device_id: "peer_audio_first".into(),
            roster_heroes: vec!["nano".into()],
            confirmed_hero: Some("nano".into()),
            mods,
        }],
        Instant::now() + Duration::from_secs(3),
    );
    assert!(
        engine
            .apply_downloaded_peer_audio_layer_for_epoch(
                epoch2,
                Some("peer_audio_first"),
                Some(&skin_sha),
                "nano",
                &audio_sha,
                &audio_vpk,
            )
            .unwrap()
    );
    // Simulate primary download failure after audio_layer succeeded.
    engine.mark_peer_download_failed_for_epoch(
        epoch2,
        Some("peer_audio_first"),
        Some(&skin_sha),
        "nano",
        "Download error",
    );
    let sg_before_end = engine.snapshot().sound_gen;
    engine.on_match_ended();
    let sg_after_end = engine.snapshot().sound_gen;
    assert_eq!(
        sg_after_end,
        sg_before_end,
        "ending the match must preserve the selector"
    );

    engine.clear_crash_sentinel();
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn round2_agent_hide_audio_vanilla_local_muted_unquarantine_and_server_url() {
    let base = unique_temp_dir("round2_agent_regressions");
    let stock = build_synthetic_stock_vpk(&base);
    let skin_vpk = build_hero_skin_vpk_bytes("nano", "peer_skin");
    let skin_sha = sha256_hex(&skin_vpk);
    let audio_vpk = build_hero_audio_vpk_with_trailing_marker("nano", 3800, b"R2AUD");
    let audio_sha = sha256_hex(&audio_vpk);
    let local_atlas_vpk = build_hero_skin_vpk_bytes("atlas", "local_atlas_skin");
    let addons_dir = base.join("addons");
    std::fs::create_dir_all(&addons_dir).unwrap();
    std::fs::write(addons_dir.join("pak01_dir.vpk"), &local_atlas_vpk).unwrap();

    let mut settings = GlamourSettings {
        allow_stranger_custom_skins: true,
        allow_stranger_custom_audio: true,
        allow_stranger_uploads: true,
        vanilla_when_peer_unmodded: true,
        ..Default::default()
    };
    let q_hash = "e".repeat(64);
    settings.quarantined_hashes.insert(q_hash.clone());
    let engine = init_engine(&base, Arc::clone(&stock), Some(settings));

    // 1. SettingsPatch.server_url change must trigger SyncAllLocalLoadouts!
    let url_eff = engine
        .handle_ui_command(UiCommand::UpdateSettings {
            patch: SettingsPatch {
                server_url: Some("http://127.0.0.1:41999".into()),
                ..Default::default()
            },
        })
        .unwrap();
    assert!(matches!(url_eff, UiCommandEffect::SyncAllLocalLoadouts));

    // 2. Hiding a peer with mounted decoupled audio must unmount audio & rotate sound_gen!
    let _ = engine.on_match_found("round2_match_1".into());
    let epoch = engine.match_epoch();
    engine.on_map_loading("start");

    // 2a. With vanilla_when_peer_unmodded=true, atlas starts vanilla before local hero is confirmed,
    //     and ReportRoster confirming local_hero_slug="atlas" MUST restore local atlas skin!
    assert!(
        !engine
            .bank
            .active_hero_files("atlas")
            .map(|(_, f)| f.keys().any(|k| k.ends_with(".vmdl_c")))
            .unwrap_or(false),
        "atlas should be vanilla before local hero confirmation under vanilla_when_peer_unmodded"
    );
    let atlas_root = "models/heroes_staging/atlas/atlas.vmdl_c";
    engine.bank.release_match_handshake();
    let before_pick = read_bank_slot_bytes(&engine, "atlas", atlas_root, 512);
    let _ = engine
        .handle_ui_command(UiCommand::ReportRoster {
            local_hero_slug: Some("atlas".into()),
            players: vec![RosterPlayerReport {
                hero_slug: "atlas".into(),
                player_name: "Me".into(),
                is_local: true,
                team: "friendly".into(),
            }],
        })
        .unwrap();
    assert!(
        engine
            .bank
            .active_hero_files("atlas")
            .map(|(_, f)| f.keys().any(|k| k.ends_with(".vmdl_c")))
            .unwrap_or(false),
        "confirming local_hero_slug=atlas via ReportRoster must restore local atlas skin"
    );
    let atlas = engine.bank.active_hero_state("atlas").unwrap();
    assert!(engine.snapshot().match_state.pending_skin_reload);
    let local_root = &atlas.files[atlas_root];
    let after_pick = read_bank_slot_bytes(&engine, "atlas", atlas_root, local_root.len());
    assert_ne!(&before_pick[..512.min(local_root.len())], &after_pick[..512.min(local_root.len())]);
    assert_eq!(after_pick.as_slice(), local_root.as_slice(), "a new root read must use our own pick");

    // 2b. Mount peer skin + decoupled audio on nano, then hide peer -> sound_gen rotates & audio unmounts!
    let desc_with_audio = HeroModDescriptor {
        hero_slug: "nano".into(),
        slice_sha256: skin_sha.clone(),
        source: "gamebanana".into(),
        gb_mod_id: Some(7901),
        gb_file_id: Some(8901),
        download_url: Some("https://files.gamebanana.com/mods/nano.vpk".into()),
        display_name: "Peer Nano".into(),
        byte_size: skin_vpk.len() as u64,
        has_visuals: true,
        has_audio: true,
        nsfw: false,
        verified_sfw: true,
        audio_layer: Some(AudioLayerDescriptor {
            slice_sha256: audio_sha.clone(),
            source: "r2".into(),
            gb_mod_id: None,
            gb_file_id: None,
            download_url: Some(format!("/v1/slices/{audio_sha}")),
            display_name: "Peer Audio".into(),
            byte_size: audio_vpk.len() as u64,
            nsfw: false,
            verified_sfw: false,
            report_count: None,
        }),
        report_count: None,
    };
    let mut p1_mods = BTreeMap::new();
    p1_mods.insert("nano".into(), desc_with_audio.clone());
    let _ = engine.process_room_state(
        &[PeerStateWire {
            device_id: "peer_hide_audio".into(),
            roster_heroes: vec!["nano".into()],
            confirmed_hero: Some("nano".into()),
            mods: p1_mods.clone(),
        }],
        Instant::now() + Duration::from_secs(3),
    );
    assert!(
        engine
            .apply_downloaded_peer_mod_for_epoch(
                epoch,
                Some("peer_hide_audio"),
                Some(&skin_sha),
                "nano",
                &skin_sha,
                &skin_vpk,
            )
            .unwrap()
    );
    assert!(
        engine
            .apply_downloaded_peer_audio_layer_for_epoch(
                epoch,
                Some("peer_hide_audio"),
                Some(&skin_sha),
                "nano",
                &audio_sha,
                &audio_vpk,
            )
            .unwrap()
    );
    let sg_before_hide = engine.snapshot().sound_gen;
    let _ = engine
        .handle_ui_command(UiCommand::SetPeerOverride {
            peer_id: "peer_hide_audio".into(),
            hidden: Some(true),
            muted: None,
            trusted: None,
        })
        .unwrap();
    let sg_after_hide = engine.snapshot().sound_gen;
    assert_eq!(
        sg_after_hide,
        (sg_before_hide + 1) % 4,
        "hiding peer with mounted audio must rotate sound_gen"
    );
    assert!(
        !engine
            .bank
            .active_hero_files("nano")
            .map(|(_, f)| f.keys().any(|k| k.ends_with(".vsnd_c")))
            .unwrap_or(false),
        "hiding peer must unmount peer audio files"
    );

    // 3. A vanilla player leaves the hero available to another publisher.
    let _ = engine.process_room_state(
        &[
            PeerStateWire {
                device_id: "speculative_peer".into(),
                roster_heroes: vec!["nano".into(), "haze".into()],
                confirmed_hero: None,
                mods: p1_mods,
            },
            PeerStateWire {
                device_id: "confirmed_vanilla_peer".into(),
                roster_heroes: vec!["nano".into()],
                confirmed_hero: Some("nano".into()),
                mods: BTreeMap::new(),
            },
        ],
        Instant::now() + Duration::from_secs(3),
    );
    assert!(
        engine
            .snapshot()
            .match_state
            .peers
            .iter()
            .any(|p| p.peer_id == "speculative_peer" && p.hero_slug == "nano"),
        "a vanilla peer has no conflicting mod"
    );

    // 4. Muted peer with blocked primary + decoupled audio_layer must NOT stay at "Downloading",
    //    and UnquarantineHash must re-evaluate active match peers and return FetchTrustedPeers!
    let mut blocked_mods = BTreeMap::new();
    blocked_mods.insert(
        "haze".into(),
        HeroModDescriptor {
            hero_slug: "haze".into(),
            slice_sha256: q_hash.clone(),
            source: "r2".into(),
            gb_mod_id: None,
            gb_file_id: None,
            download_url: Some(format!("/v1/slices/{q_hash}")),
            display_name: "Quarantined Primary".into(),
            byte_size: 4096,
            has_visuals: true,
            has_audio: true,
            nsfw: false,
            verified_sfw: false,
            audio_layer: Some(AudioLayerDescriptor {
                slice_sha256: audio_sha.clone(),
                source: "r2".into(),
                gb_mod_id: None,
                gb_file_id: None,
                download_url: Some(format!("/v1/slices/{audio_sha}")),
                display_name: "Decoupled Audio".into(),
                byte_size: audio_vpk.len() as u64,
                nsfw: false,
                verified_sfw: false,
                report_count: None,
            }),
            report_count: None,
        },
    );
    let _ = engine
        .handle_ui_command(UiCommand::SetPeerOverride {
            peer_id: "peer_muted_blocked".into(),
            hidden: None,
            muted: Some(true),
            trusted: None,
        })
        .unwrap();
    let _ = engine.process_room_state(
        &[PeerStateWire {
            device_id: "peer_muted_blocked".into(),
            roster_heroes: vec!["haze".into()],
            confirmed_hero: Some("haze".into()),
            mods: blocked_mods,
        }],
        Instant::now() + Duration::from_secs(3),
    );
    let muted_peer = engine
        .snapshot()
        .match_state
        .peers
        .into_iter()
        .find(|p| p.peer_id == "peer_muted_blocked")
        .expect("muted peer present");
    assert_ne!(
        muted_peer.status, "Downloading",
        "muted peer with blocked primary + decoupled audio_layer must not stick in Downloading"
    );

    let unq_eff = engine
        .handle_ui_command(UiCommand::UnquarantineHash {
            hash: Some(q_hash),
        })
        .unwrap();
    assert!(
        matches!(unq_eff, UiCommandEffect::FetchTrustedPeers(_)),
        "UnquarantineHash during active match must return FetchTrustedPeers"
    );

    // 5. Downgrading a GameBanana descriptor to R2 after GB 404 enforces granular stranger policy!
    let _ = engine
        .handle_ui_command(UiCommand::UpdateSettings {
            patch: SettingsPatch {
                allow_stranger_custom_skins: Some(true),
                allow_stranger_custom_audio: Some(false),
                ..Default::default()
            },
        })
        .unwrap();
    let mut gb_desc = desc_with_audio;
    let layer = gb_desc.audio_layer.as_mut().unwrap();
    layer.source = "gamebanana".into();
    layer.gb_file_id = Some(8902);
    layer.download_url = Some("https://files.gamebanana.com/mods/nano_sound.vpk".into());
    let gb_room = [PeerStateWire {
        device_id: "peer_gb_404".into(),
        roster_heroes: vec!["nano".into()],
        confirmed_hero: Some("nano".into()),
        mods: BTreeMap::from([("nano".into(), gb_desc)]),
    }];
    let deadline = Instant::now() + Duration::from_secs(3);
    engine.process_room_state(&gb_room, deadline);
    engine.downgrade_peer_descriptor_to_r2(epoch, Some("peer_gb_404"), &skin_sha, "nano");
    engine.downgrade_peer_audio_layer_to_r2(epoch, Some("peer_gb_404"), &skin_sha, "nano", &audio_sha);
    // Repeating the original room message must not grant GameBanana trust
    // to either layer after falling back to a custom upload.
    engine.process_room_state(&gb_room, deadline);
    let plan = engine.peer_fetch_plan(epoch, Some("peer_gb_404"), "nano", &gb_room[0].mods["nano"]);
    assert!(plan.need_primary && !plan.need_audio_layer);
    assert_eq!(
        engine
            .snapshot()
            .match_state
            .peers
            .iter()
            .find(|p| p.peer_id == "peer_gb_404")
            .map(|p| p.source.as_str()),
        Some("r2"),
        "downgrade_peer_descriptor_to_r2 must flip active peer descriptor source to r2"
    );
    assert!(
        !engine.is_r2_fully_allowed_for_descriptor(Some("peer_gb_404"), true, true),
        "combined skin+audio R2 fallback from untrusted stranger must be denied when stranger custom audio is disabled"
    );
    assert!(
        engine.is_r2_fully_allowed_for_descriptor(Some("peer_gb_404"), true, false),
        "skin-only R2 fallback from untrusted stranger must be allowed when stranger custom skins are enabled"
    );
    engine.on_match_ended();
    engine.on_match_found("round2_match_2".into());
    engine.process_room_state(&gb_room, deadline);
    assert_eq!(engine.snapshot().match_state.peers[0].source, "gamebanana");

    engine.clear_crash_sentinel();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn mixed_archives_select_and_export_only_their_working_slots() {
    use glamour_agent::library::LocalModLibrary;
    use glamour_safety::validator::SafetyPolicy;
    use glamour_vrf::hero_catalog::HeroCatalog;
    use glamour_vrf::sound_switch::HeroSoundSlotPlan;

    let base = unique_temp_dir("mixed_slots");
    let stock = build_synthetic_stock_vpk(&base);
    let catalog = HeroCatalog::from_stock_vpk(&stock).unwrap();
    let plan = HeroSoundSlotPlan::build_lazy_for_catalog(
        &stock, &catalog, "nano", "soundevents/hero/nano.vsndevts_c", 4,
    ).unwrap();
    let plans = BTreeMap::from([("nano".into(), plan)]);
    let addons = base.join("addons");
    let library = base.join("library");
    let cache = base.join("cache");
    std::fs::create_dir_all(&addons).unwrap();
    std::fs::create_dir_all(&library).unwrap();
    let model = "models/heroes_staging/nano/nano.vmdl_c";
    let sound = "sounds/abilities/nano/cast.vsnd_c";
    let skin = make_model_bytes("nano", "custom");
    let audio = make_pcm16_vsnd_bytes(1600);
    let mixed = build_vpk_bytes(&[(model, &skin), (sound, &audio)]);
    let skin_only = build_vpk_bytes(&[(model, &skin)]);
    let audio_only = build_vpk_bytes(&[(sound, &audio)]);

    // These stale paths match the hero's directory, but no current root references them.
    std::fs::write(addons.join("pak01_dir.vpk"), build_vpk_bytes(&[
        ("models/heroes_staging/nano/retired.vtex_c", b"old"),
        ("sounds/abilities/nano/retired.vsnd_c", b"old"),
    ])).unwrap();
    std::fs::write(addons.join("pak02_dir.vpk"), build_vpk_bytes(&[
        (model, b"broken"), (sound, &audio),
    ])).unwrap();
    std::fs::write(addons.join("猫猫.VPK"), build_vpk_bytes(&[
        (model, &skin), (sound, b"broken"),
        ("models/heroes_staging/nano/notes.txt", b"local only"),
    ])).unwrap();
    std::fs::write(library.join("full.vpk"), &mixed).unwrap();
    let long_name = format!("sounds/abilities/nano/{}.vsnd_c", "x".repeat(260));
    std::fs::write(library.join("long_path.vpk"), build_vpk_bytes(&[
        (model, &skin), (sound, &audio), (&long_name, &audio),
    ])).unwrap();
    let custom = "sounds/custom_pack/voice.vsnd_c";
    let mut script = VrfResource::parse(&make_soundevent_bytes("nano")).unwrap();
    let mut events = Kv3Document::parse(&script.blocks[0].data).unwrap();
    events.root.get_mut("Hero_nano.Cast").unwrap()
        .set_field("vsnd_files", Kv3Node::string(custom)).unwrap();
    script.blocks[0].data = events.serialize(false).unwrap();
    std::fs::write(library.join("redirect.vpk"), build_vpk_bytes(&[
        ("soundevents/hero/nano.vsndevts_c", &script.serialize().unwrap()),
        (custom, &audio), ("sounds/ui/unrelated.vsnd_c", b"UI"),
    ])).unwrap();
    for name in ["pak02_000.vpk", "pack.disabled.vpk", "backup.vpk.disabled", ".hidden.vpk"] {
        std::fs::write(addons.join(name), &mixed).unwrap();
    }
    let scan = |policy: &SafetyPolicy| {
        LocalModLibrary::scan_with_cache(
            &stock, &catalog, &plans, &addons, &library, policy, Some(&cache),
        ).unwrap()
    };
    for hits in [0, 6] {
        let (lib, stats) = scan(&SafetyPolicy::default());
        assert_eq!(stats.total_vpks, 6);
        assert_eq!(stats.cache_hits, hits);
        let mods = &lib.by_hero["nano"];
        assert_eq!(mods.len(), 6);
        assert!(mods[0].corrupt);
        assert!(lib.export_hero_slice_vpk(&mods[0]).is_err());
        assert!(mods[0].safety_notes.iter().any(|n| n.contains("No skin assets")));
        assert!(mods[0].safety_notes.iter().any(|n| n.contains("No audio cues")));
        let (voice, visual, full) = (&mods[1], &mods[2], &mods[3]);
        assert_eq!(lib.selected_slot_id("nano", None, |m| m.has_visuals), Some(visual.id.clone()));
        assert_eq!(lib.selected_slot_id("nano", None, |m| m.has_audio), Some(voice.id.clone()));
        assert!(voice.has_both_layers() && visual.has_both_layers());
        assert!(voice.has_audio && !voice.has_visuals && voice.audio_safety_ok);
        assert!(visual.has_visuals && !visual.has_audio && visual.skin_safety_ok);
        assert!(visual.summary.other_files.is_empty());
        assert!(!voice.is_local_only() && !visual.is_local_only());
        assert_eq!(visual.slice_byte_size, skin_only.len() as u64);
        assert_eq!(voice.slice_byte_size, audio_only.len() as u64);
        assert_eq!(lib.export_hero_slice_vpk(visual).unwrap().0, skin_only);
        assert_eq!(lib.export_hero_slice_vpk(voice).unwrap().0, audio_only);
        assert_eq!(lib.export_combined_hero_slice_vpk(Some(visual), Some(voice)).unwrap().0, mixed);
        assert_eq!(full.skin_byte_size(), skin_only.len() as u64);
        assert_eq!(full.audio_byte_size(), audio_only.len() as u64);
        assert_eq!(full.slice_byte_size, mixed.len() as u64);
        let long = &mods[4];
        // The over-long path stays local; the rest of the pack is still shared.
        assert!(long.skin_safety_ok && long.audio_safety_ok && !long.corrupt);
        assert_eq!(lib.export_hero_slice_vpk(long).unwrap().0, mixed);
        let redirected = &mods[5];
        assert!(redirected.has_audio && redirected.audio_safety_ok && !redirected.corrupt);
        let bytes = lib.export_hero_slice_vpk(redirected).unwrap().0;
        let peer = VpkArchive::open_untrusted_inline_from_bytes(bytes, 1024 * 1024).unwrap();
        assert!(peer.contains(custom));
        assert!(!peer.contains("sounds/ui/unrelated.vsnd_c"));
        let (files, count) = plans["nano"].materialize_mod_overrides(0, &peer).unwrap();
        assert_eq!(count, 1);
        assert_eq!(files.values().next(), Some(&audio));
    }

    // Include the directory bytes in each limit. Crossing the cap for the
    // combined VPK alone still leaves both separately transmitted slots usable.
    let mut policy = SafetyPolicy {
        max_bundle_bytes: audio_only.len(),
        ..SafetyPolicy::default()
    };
    let full = scan(&policy).0.by_hero["nano"][3].clone();
    assert!(full.skin_safety_ok && full.audio_safety_ok && !full.is_local_only());
    policy.max_bundle_bytes -= 1;
    let full = scan(&policy).0.by_hero["nano"][3].clone();
    assert!(full.skin_safety_ok && !full.audio_safety_ok && !full.is_local_only());
    assert!(full.has_audio && full.has_visuals && !full.corrupt);
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn skin_slices_keep_nested_mesh_textures_without_unrelated_references() {
    use glamour_safety::classifier::classify_vpk;
    use glamour_vrf::hero_catalog::HeroCatalog;
    use glamour_vrf::remap::remap_hero_mod;

    fn references(paths: &[&str]) -> Vec<u8> {
        let entries = paths.iter().map(|&path| RerEntry {
            resource_id: resource_id_hash(path),
            path: path.into(),
            flags: 0,
        }).collect::<Vec<_>>();
        VrfResource {
            header_version: RESOURCE_HEADER_VERSION,
            resource_version: 1,
            blocks: vec![VrfBlock {
                tag: *b"RERL",
                data: serialize_rerl(&entries).unwrap(),
            }],
            trailing_data: Vec::new(),
        }.serialize().unwrap()
    }

    let base = unique_temp_dir("nested_skin");
    let stock = build_synthetic_stock_vpk(&base);
    let catalog = HeroCatalog::from_stock_vpk(&stock).unwrap();
    let roots = &catalog.heroes["nano"].roots;
    let model = references(&["custom/outer.vmesh", "custom/unrelated.vsnd"]);
    let outer = references(&["custom/inner.vmesh"]);
    let inner = references(&["custom/paint.vmat"]);
    let material = references(&["custom/color.vtex"]);
    let files: [(&str, &[u8]); 6] = [
        (roots.model_vmdl_c.as_deref().unwrap(), &model),
        ("custom/outer.vmesh_c", &outer),
        ("custom/inner.vmesh_c", &inner),
        ("custom/paint.vmat_c", &material),
        ("custom/color.vtex_c", b"color"),
        ("custom/unrelated.vsnd_c", b"sound"),
    ];
    let original = VpkArchive::from_bytes(build_vpk_bytes(&files)).unwrap();
    let cls = classify_vpk(&catalog, &original).unwrap();
    let hero = &cls.heroes["nano"];
    assert_eq!(hero.texture_files, ["custom/color.vtex_c"]);
    assert!(hero.sound_files.is_empty());
    let selected: Vec<_> = files.iter().copied().filter(|(p, _)| {
        hero.model_files.iter().chain(&hero.material_files).chain(&hero.texture_files)
            .any(|path| path == p)
    }).collect();
    let received = VpkArchive::from_bytes(build_vpk_bytes(&selected)).unwrap();
    let local = remap_hero_mod(&stock, &original, roots, 0).unwrap();
    let peer = remap_hero_mod(&stock, &received, roots, 0).unwrap();
    assert_eq!(local.textures_slotted, 1);
    assert_eq!(peer.files, local.files);
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn real_peer_mount_timing() {
    let fixture = |name| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_file());
    let (Some(stock), Some(slice)) = (fixture("GLAMOUR_TEST_STOCK_VPK"), fixture("GLAMOUR_TEST_PEER_SLICE")) else {
        eprintln!("Skipping real mount timing without stock and peer VPKs");
        return;
    };
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-fixtures").join(format!("mount-{}-{}", std::process::id(), DeviceIdentity::generate().device_id));
    let rx_addons = base.join("addons");
    let rx_library = base.join("library");
    let rx_cache = base.join("cache");
    std::fs::create_dir_all(&rx_addons).unwrap();
    std::fs::create_dir_all(&rx_library).unwrap();
    let stock_path = stock;
    let stock = Arc::new(VpkArchive::open(&stock_path).unwrap());
    let sender_id = DeviceIdentity::generate();
    let receiver_id = DeviceIdentity::generate();

    let rx_cfg_path = base.join("rx_settings.json");
    let mut rx_settings = GlamourSettings {
        cache_cap_mb: 4096,
        ..Default::default()
    };
    rx_settings
        .trusted_peers
        .insert(sender_id.device_id.clone());
    rx_settings.save(&rx_cfg_path).unwrap();

    let receiver = GlamourEngine::initialize(
        receiver_id,
        Arc::clone(&stock),
        &rx_addons,
        &rx_library,
        rx_cfg_path,
        rx_cache,
        BTreeMap::new(),
        false,
    )
    .unwrap();
    let decoded_vpk = std::fs::read(slice).unwrap();
    let decoded_sha = sha256_hex(&decoded_vpk);
    let sender_peer_id = sender_id.device_id;
    let hero_slug = "familiar";
    let display_name = "Rem";
    let (has_visuals, has_audio) = (true, true);
    let desc = HeroModDescriptor {
        hero_slug: hero_slug.to_string(),
        slice_sha256: decoded_sha.clone(),
        source: "r2".into(),
        gb_mod_id: None,
        gb_file_id: None,
        download_url: Some(format!("/v1/slices/{decoded_sha}")),
        display_name: display_name.to_string(),
        byte_size: decoded_vpk.len() as u64,
        has_visuals,
        has_audio,
        nsfw: false,
        verified_sfw: true,
        audio_layer: None,
        report_count: None,
    };
    let mut mods = BTreeMap::new();
    mods.insert(hero_slug.to_string(), desc);
    let peer_wire = PeerStateWire {
        device_id: sender_peer_id.to_string(),
        roster_heroes: vec![hero_slug.to_string()],
        confirmed_hero: Some(hero_slug.to_string()),
        mods,
    };
    for round in 0..3 {
        let start = Instant::now();
        receiver.on_match_found(format!("timing-{round}"));
        receiver.process_room_state(std::slice::from_ref(&peer_wire), start + Duration::from_secs(30));
        let observer = receiver.clone();
        let visual = std::thread::spawn(move || {
            while start.elapsed() < Duration::from_secs(10) {
                if let Some(active) = observer.bank.active_hero_state(hero_slug)
                    && active.files.keys().any(|path| path.ends_with(".vmdl_c"))
                {
                    return (start.elapsed(), active.files.keys().any(|path| path.ends_with(".vsnd_c")));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            panic!("missing visual mount");
        });
        assert!(receiver.apply_downloaded_peer_mod(hero_slug, &decoded_sha, &decoded_vpk).unwrap());
        let elapsed = start.elapsed();
        let (visual_time, audio_present) = visual.join().unwrap();
        assert!(receiver.bank.active_hero_state(hero_slug).unwrap().files.keys().any(|path| path.ends_with(".vsnd_c")));
        eprintln!("round {round} visuals {visual_time:?} audio {elapsed:?}");
        if round == 0 {
            assert!(!audio_present);
        } else {
            assert!(visual_time < Duration::from_millis(500));
            assert!(elapsed < Duration::from_millis(1500));
        }
        receiver.on_match_ended();
    }
    drop(receiver);
    std::fs::remove_dir_all(base).unwrap();
}
