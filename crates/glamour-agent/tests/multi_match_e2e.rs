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
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use glamour_agent::config::{
    HeroModDescriptor, PeerStateWire, RosterPlayerReport, SettingsPatch, GlamourSettings,
    UiCommand,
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
    let mut owned_entries: Vec<(String, Vec<u8>)> = Vec::new();
    owned_entries.push((
        "scripts/heroes.vdata_c".into(),
        make_heroes_vdata_bytes(TEST_HEROES),
    ));
    owned_entries.push((
        EIGHT_TRACK_SOUNDSTACK_PATH.into(),
        make_soundstack_bytes(),
    ));

    let stock_sound = make_pcm16_vsnd_bytes(800);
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
    let (chunk_idx, chunk) = engine
        .bank
        .chunks
        .iter()
        .enumerate()
        .find(|(_, c)| c.slug == slug)
        .expect("hero chunk must exist");
    let slot = chunk
        .slots
        .iter()
        .find(|s| s.path == slot_path)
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

    let (atlas_audio_vpk, raw_expected_mod_snd) = build_hero_audio_vpk_bytes("atlas", 2400);
    let expected_mod_snd =
        glamour_vrf::vrf::align_vrf_file_size_256(&raw_expected_mod_snd).unwrap();
    std::fs::write(library.join("atlas_custom_sfx.vpk"), &atlas_audio_vpk).unwrap();

    let stock_snd = stock.read_entry("sounds/abilities/atlas/cast.vsnd_c").unwrap();
    assert_ne!(raw_expected_mod_snd, stock_snd);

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

    // Match 1: sound_gen advances 0 -> 1 and local audio is immediately populated in r1.
    let _ = engine.on_match_found("match_1001".into());
    let snap_m1 = engine.snapshot();
    assert!(snap_m1.match_state.in_match);
    assert_eq!(snap_m1.match_state.match_id.as_deref(), Some("match_1001"));
    assert_eq!(snap_m1.sound_gen, 1);

    let slot_r1 = format!("sounds/glamour/atlas/r1/{slot_stem}_c");
    assert!(
        engine.bank.has_active_file("atlas", &slot_r1),
        "Match 1 must immediately populate local audio in r1"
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

    // Match 2: sound_gen advances 1 -> 2, Match 1 peer state stays gone, local audio populates r2.
    let _ = engine.on_match_found("match_2002".into());
    let snap_m2 = engine.snapshot();
    assert!(snap_m2.match_state.in_match);
    assert_eq!(snap_m2.match_state.match_id.as_deref(), Some("match_2002"));
    assert_eq!(snap_m2.sound_gen, 2);
    assert!(snap_m2.match_state.peers.is_empty());
    assert!(engine.peer_confirmed_hero("peer_match1_only").is_none());

    let slot_r2 = format!("sounds/glamour/atlas/r2/{slot_stem}_c");
    assert!(
        engine.bank.has_active_file("atlas", &slot_r2),
        "Match 2 must immediately populate local audio in r2"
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

    let applied = engine
        .apply_downloaded_peer_mod("nano", &peer_b_sha, &peer_b_vpk)
        .unwrap();
    assert!(applied);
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
                "peers": [],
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
        vanilla_when_peer_unmodded: false,
        ..Default::default()
    };
    let engine = init_engine(&base, Arc::clone(&stock), Some(settings));
    let _ = engine.on_match_found("match_audio_rot_wrap".into());
    engine.on_map_loading("start");
    assert_eq!(engine.snapshot().sound_gen, 1);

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
        3,
        "two concurrent late audio mounts after map load must advance sound_gen 1 -> 2 -> 3"
    );

    // Mount two more late audio mods to wrap `sound_gen` around 3 -> 0 -> 1.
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
        final_gen, 1,
        "four late audio rotations from r1 must wrap cleanly around NUM_ROTATING_GENS (1->2->3->0->1)"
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
