pub mod audio_cdr;
pub mod classifier;
pub mod validator;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("VRF error: {0}")]
    Vrf(#[from] glamour_vrf::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use glamour_vrf::hero_catalog::HeroCatalog;
    use glamour_vrf::kv3_ast::{Kv3Document, Kv3Node, Kv3Value};
    use glamour_vrf::remap::remap_hero_mod;
    use glamour_vrf::sound_switch::HeroSoundSlotPlan;
    use glamour_vrf::vpk::VpkArchive;
    use glamour_vrf::vrf::VrfResource;

    use crate::classifier::{classify_vpk, scan_addons_dir};
    use crate::validator::{SafetyPolicy, ViolationKind, validate_hero_files};
    use glamour_vrf::{discover_deadlock_citadel_dir, discover_stock_vpk_path, env_test_vpk_path};

    #[test]
    fn real_deadlock_catalog_and_addons_scanner() {
        let Some(citadel) = discover_deadlock_citadel_dir() else {
            return;
        };
        let stock = VpkArchive::open(citadel.join("pak01_dir.vpk")).unwrap();
        let catalog = HeroCatalog::from_stock_vpk(&stock).unwrap();
        println!("[DIAG] HeroCatalog discovered {} active heroes", catalog.heroes.len());
        assert!(catalog.heroes.len() >= 35);
        assert!(catalog.get("atlas").is_some());
        assert!(catalog.get("nano").is_some());
        assert!(catalog.get("inferno").is_some());

        // Scan real installed addons/ folder (HUD packs etc. should classify as global-only!).
        let addons_dir = citadel.join("addons");
        if addons_dir.exists() {
            let scanned = scan_addons_dir(&catalog, &addons_dir).unwrap();
            println!("[DIAG] Scanned {} installed VPKs in addons/", scanned.len());
            // The first archive may be a skin. Check the contents of every
            // exported slice regardless of the user's addon numbering.
            for archive in scanned {
                for slice in archive.heroes.values() {
                    for path in slice.model_files.iter()
                        .chain(&slice.material_files)
                        .chain(&slice.texture_files)
                        .chain(&slice.sound_files)
                        .chain(&slice.particle_files)
                        .chain(&slice.other_files)
                    {
                        assert!(!glamour_vrf::hero_catalog::is_shared_global_asset(path),
                            "global asset {path} in hero {}", slice.hero_slug);
                    }
                }
            }
        }

        // Classify hero skin VPK -> strictly hero `nano`.
        if let Some(calico_path) = env_test_vpk_path("GLAMOUR_TEST_SKIN_VPK") {
            let calico_vpk = VpkArchive::open(calico_path).unwrap();
            let cls = classify_vpk(&catalog, &calico_vpk).unwrap();
            assert_eq!(cls.global_only_entries, 0);
            assert!(cls.heroes.contains_key("nano"));
            assert_eq!(cls.heroes.len(), 1);
            let nano_slice = &cls.heroes["nano"];
            assert_eq!(nano_slice.model_files.len(), 1);
            assert_eq!(nano_slice.texture_files.len(), 8);
            println!(
                "[DIAG] Swedish Calico classified: 1 hero (nano), {} files, {:.2} MB",
                nano_slice.file_count(),
                nano_slice.total_bytes as f64 / (1024.0 * 1024.0)
            );
        }

        // Classify Ed Edd n Eddy SFX -> 30+ heroes isolated, global sounds stripped cleanly!
        if let Some(ed_path) = env_test_vpk_path("GLAMOUR_TEST_SFX_VPK") {
            let ed_vpk = VpkArchive::open(ed_path).unwrap();
            let cls = classify_vpk(&catalog, &ed_vpk).unwrap();
            println!(
                "[DIAG] Ed Edd n Eddy classified: {} heroes, {} global-only stripped",
                cls.heroes.len(),
                cls.global_only_entries
            );
            assert!(cls.heroes.len() >= 30);
            assert!(cls.global_only_entries >= 1500);
            assert!(cls.heroes.contains_key("atlas"));
        }
    }

    #[test]
    fn real_deadlock_safety_validator_passes_legit_mods_and_blocks_cheats() {
        let (Some(stock_path), Some(calico_path), Some(ed_path)) = (
            discover_stock_vpk_path(),
            env_test_vpk_path("GLAMOUR_TEST_SKIN_VPK"),
            env_test_vpk_path("GLAMOUR_TEST_SFX_VPK"),
        ) else {
            return;
        };
        let stock = VpkArchive::open(stock_path).unwrap();
        let catalog = HeroCatalog::from_stock_vpk(&stock).unwrap();
        let policy = SafetyPolicy::default();

        // 1. Legit Swedish Calico MUST PASS!
        let nano = catalog.get("nano").unwrap();
        let calico_mod = VpkArchive::open(calico_path).unwrap();
        let cal_bundle = remap_hero_mod(&stock, &calico_mod, &nano.roots, 0).unwrap();
        let stock_nano_model = stock
            .read_entry(nano.roots.model_vmdl_c.as_deref().unwrap())
            .unwrap();
        let cal_report = validate_hero_files(
            &policy,
            &cal_bundle.files,
            Some(&stock_nano_model),
            Some(&stock),
            None,
        );
        assert!(
            cal_report.passed,
            "Swedish Calico should pass safety checks, got violations: {:?}",
            cal_report.violations
        );
        assert_eq!(cal_report.checked_models, 1);
        assert_eq!(cal_report.checked_materials, 3);
        assert_eq!(cal_report.checked_textures, 8);

        // 2. Legit Abrams Ed Edd n Eddy slice MUST PASS!
        let atlas = catalog.get("atlas").unwrap();
        let ed_mod = VpkArchive::open(ed_path).unwrap();
        let se_path = atlas.roots.hero_soundevents_c.as_deref().unwrap();
        let plan = HeroSoundSlotPlan::build(&stock, "atlas", se_path, 4).unwrap();
        let (r0_files, _) = plan.materialize_generation(0, Some(&ed_mod)).unwrap();
        let mut stock_lookup = BTreeMap::new();
        for (stock_logical, stem) in &plan.stock_to_slot_stem {
            stock_lookup.insert(
                format!("sounds/glamour/atlas/r0/{stem}_c"),
                format!("{stock_logical}_c"),
            );
        }
        let abr_report = validate_hero_files(
            &policy,
            &r0_files,
            None,
            Some(&stock),
            Some(&stock_lookup),
        );
        assert!(
            abr_report.passed,
            "Abrams Ed Edd n Eddy slice should pass safety checks, got violations: {:?}",
            abr_report.violations
        );
        assert!(abr_report.checked_sounds >= 50);

        // 3. Adversarial cheat #1: Wallhack material (F_DISABLE_Z_BUFFERING = 1) & invisible opacity (0.05) -> MUST REJECT!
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
        if let Some(Kv3Value::Array(ints)) = doc.root.get_mut("m_intParams").map(|n| &mut n.value) {
            ints.push(Kv3Node::object(vec![
                ("m_name".into(), Kv3Node::string("F_DISABLE_Z_BUFFERING")),
                ("m_nValue".into(), Kv3Node { flag: 0, value: Kv3Value::Int64(1) }),
            ]));
        }
        if let Some(Kv3Value::Array(floats)) =
            doc.root.get_mut("m_floatParams").map(|n| &mut n.value)
        {
            floats.push(Kv3Node::object(vec![
                ("m_name".into(), Kv3Node::string("g_flOpacityScale1")),
                ("m_flValue".into(), Kv3Node::double(0.05)),
            ]));
        }
        data_blk.data = doc.serialize(true).unwrap();
        let cheat_mat_bytes = mat_vrf.serialize().unwrap();
        let mut cheat_files = BTreeMap::new();
        cheat_files.insert("models/glamour/nano/r0/mat_00.vmat_c".into(), cheat_mat_bytes);
        let mat_report = validate_hero_files(&policy, &cheat_files, None, None, None);
        assert!(!mat_report.passed);
        assert!(
            mat_report
                .violations
                .iter()
                .any(|v| v.kind == ViolationKind::MaterialNoZBuffer)
        );
        assert!(
            mat_report
                .violations
                .iter()
                .any(|v| v.kind == ViolationKind::MaterialTooTransparent)
        );

        // 4. Adversarial cheat #2: Ear-rape 0 dBFS full-scale square-wave PCM16 audio -> MUST REJECT!
        // Grab any PCM16 sound from Ed Edd n Eddy and replace its trailing payload with max-amplitude square wave.
        let mut loud_test_ran = false;
        for (slot_p, bytes) in &r0_files {
            let mut svrf = VrfResource::parse(bytes).unwrap();
            let ctrl = svrf.blocks.iter().find(|b| &b.tag == b"CTRL").unwrap();
            let sdoc = Kv3Document::parse(&ctrl.data).unwrap();
            let fmt = sdoc
                .root
                .get("m_vSound")
                .and_then(|v| v.get("m_nFormat"))
                .and_then(Kv3Node::as_str);
            if fmt == Some("PCM16") && svrf.trailing_data.len() >= 1024 {
                // Fill with full-scale +32767 / -32768 (0.0 dBFS RMS!)
                let (chunks, _) = svrf.trailing_data.as_chunks_mut::<2>();
                for chunk in chunks {
                    *chunk = i16::MAX.to_le_bytes();
                }
                let ear_rape = svrf.serialize().unwrap();
                let mut map = BTreeMap::new();
                map.insert(slot_p.clone(), ear_rape);
                let loud_report = validate_hero_files(&policy, &map, None, None, None);
                assert!(!loud_report.passed);
                assert!(
                    loud_report
                        .violations
                        .iter()
                        .any(|v| v.kind == ViolationKind::AudioTooLoud)
                );
                loud_test_ran = true;
                break;
            }
        }
        assert!(loud_test_ran, "expected at least one PCM16 sound in Abrams slice");

        // 5. Adversarial cheat #3: Oversized >160 MiB bundle -> MUST REJECT!
        let mut big = BTreeMap::new();
        big.insert(
            "models/glamour/nano/r0/dummy.bin".into(),
            vec![0u8; policy.max_bundle_bytes + 1024],
        );
        let big_report = validate_hero_files(&policy, &big, None, None, None);
        assert!(!big_report.passed);
        assert!(
            big_report
                .violations
                .iter()
                .any(|v| v.kind == ViolationKind::OversizedBundle)
        );
    }

    #[test]
    fn default_safety_policy_unlocks_4k_skin_bundle_sizes_and_blocks_over_160_mib() {
        use glamour_vrf::vrf::{RESOURCE_HEADER_VERSION, VrfBlock};

        fn synth_4k_bc7_vtex() -> Vec<u8> {
            // 4096x4096 BC7 (fmt=20, 1 mip) = 16 MiB valid VTEX payload.
            let mut hdr = vec![0u8; 40];
            hdr[0..2].copy_from_slice(&1u16.to_le_bytes()); // version = 1
            hdr[20..22].copy_from_slice(&4096u16.to_le_bytes());
            hdr[22..24].copy_from_slice(&4096u16.to_le_bytes());
            hdr[24..26].copy_from_slice(&1u16.to_le_bytes()); // depth = 1
            hdr[26] = 20; // BC7
            hdr[27] = 1; // mip_count = 1
            let vrf = VrfResource {
                header_version: RESOURCE_HEADER_VERSION,
                resource_version: 1,
                blocks: vec![VrfBlock {
                    tag: *b"DATA",
                    data: hdr,
                }],
                trailing_data: vec![0u8; 16 * 1024 * 1024],
            };
            vrf.serialize().unwrap()
        }

        let policy = SafetyPolicy::default();
        assert_eq!(policy.max_bundle_bytes, 160 * 1024 * 1024);

        // 96 MiB uncompressed 4K skin bundle (6 x 16 MiB BC7 4K textures) fits cleanly within the 160 MiB cap.
        let tex_16m = synth_4k_bc7_vtex();
        let mut skin_4k = BTreeMap::new();
        for i in 0..6 {
            skin_4k.insert(
                format!("models/glamour/warden/r0/tex_xl_{i:02}.vtex_c"),
                tex_16m.clone(),
            );
        }
        let ok_rep = validate_hero_files(&policy, &skin_4k, None, None, None);
        assert!(
            ok_rep.passed,
            "96 MiB 4K skin bundle must pass default size cap, got: {:?}",
            ok_rep.violations
        );

        // 160 MiB + 1 byte must fail OversizedBundle.
        let mut over = BTreeMap::new();
        over.insert(
            "models/glamour/warden/r0/dummy.bin".into(),
            vec![0u8; policy.max_bundle_bytes + 1],
        );
        let fail_rep = validate_hero_files(&policy, &over, None, None, None);
        assert!(!fail_rep.passed);
        assert!(
            fail_rep
                .violations
                .iter()
                .any(|v| v.kind == ViolationKind::OversizedBundle)
        );
    }

    #[test]
    fn all_stock_hero_models_and_textures_pass_structural_validation() {
        let Some(stock_path) = discover_stock_vpk_path() else {
            return;
        };
        let stock = VpkArchive::open(stock_path).unwrap();
        let catalog = HeroCatalog::from_stock_vpk(&stock).unwrap();
        let policy = SafetyPolicy::default();

        let mut checked_models = 0usize;
        for (slug, info) in &catalog.heroes {
            let Some(m_path) = info.roots.model_vmdl_c.as_deref() else {
                continue;
            };
            let raw = stock.read_entry(m_path).unwrap();
            let mut map = BTreeMap::new();
            map.insert(m_path.to_string(), raw.clone());
            let rep = validate_hero_files(&policy, &map, Some(&raw), Some(&stock), None);
            assert!(
                rep.passed,
                "stock hero model {slug} ({m_path}) failed structural validation: {:?}",
                rep.violations
            );
            checked_models += 1;
        }
        assert!(checked_models >= 40);

        let mut checked_texs = 0usize;
        for path in stock
            .entries
            .keys()
            .filter(|k| k.ends_with(".vtex_c") && k.starts_with("models/heroes_"))
            .take(120)
        {
            let raw = stock.read_entry(path).unwrap();
            let mut map = BTreeMap::new();
            map.insert(path.clone(), raw);
            let rep = validate_hero_files(&policy, &map, None, Some(&stock), None);
            assert!(
                rep.passed,
                "stock hero texture {path} failed structural validation: {:?}",
                rep.violations
            );
            checked_texs += 1;
        }
        assert!(checked_texs >= 100);
        println!(
            "[DIAG] Hardened structural validation passed 0 false positives across {checked_models} stock hero models and {checked_texs} hero textures!"
        );
    }

    #[test]
    fn audio_cdr_accepts_bounded_ffmpeg_id3v2_and_rejects_oversized_or_malformed_tags() {
        use crate::audio_cdr::strip_leading_id3v2;

        // Standard FFmpeg Lavf ID3v2.4 header (10-byte header + 35-byte TSSE body = 45 bytes).
        let mut tagged = vec![b'I', b'D', b'3', 4, 0, 0, 0, 0, 0, 35];
        tagged.extend_from_slice(&[0u8; 35]);
        let mp3_frame = [0xFFu8, 0xFB, 0x90, 0x64, 0x00, 0x01];
        tagged.extend_from_slice(&mp3_frame);

        let stripped = strip_leading_id3v2(&tagged).expect("valid FFmpeg ID3v2.4 header must strip");
        assert_eq!(stripped, &mp3_frame);

        // Oversized (>64 KiB) ID3v2 tag must be rejected as an anti-smuggling safeguard.
        // Synchsafe 70_000 = 0x04, 0x22, 0x70 -> (4 << 14) | (34 << 7) | 112 = 70000.
        let mut huge = vec![b'I', b'D', b'3', 4, 0, 0, 0, 4, 34, 112];
        huge.resize(10 + 70_000 + 4, 0);
        assert!(strip_leading_id3v2(&huge).is_err());

        // Non-synchsafe size byte (MSB set) must be rejected.
        let bad_sync = [b'I', b'D', b'3', 4, 0, 0, 0x80, 0, 0, 10, 0xFF, 0xFB];
        assert!(strip_leading_id3v2(&bad_sync).is_err());
    }

    #[test]
    fn audio_policy_allows_finite_ult_replacements_and_normal_vo_while_blocking_loop_grief_and_excess_duration()
    {
        use glamour_vrf::vpk::{VPK_INLINE_ARCHIVE, VpkDirSpec, build_vpk_v2_dir, crc32};
        use glamour_vrf::vrf::{RESOURCE_HEADER_VERSION, VrfBlock};

        fn synth_pcm_vsnd(duration_secs: f32, loop_start: i32) -> Vec<u8> {
            // Quiet valid PCM16 payload (~-24 dBFS, well below -2.5 dBFS ear-rape cap).
            let frames = (duration_secs * 44100.).round() as u32;
            let mut tail = Vec::with_capacity(frames as usize * 2);
            for i in 0..frames {
                let sample: i16 = if i % 2 == 0 { 2000 } else { -2000 };
                tail.extend_from_slice(&sample.to_le_bytes());
            }
            let vsound = Kv3Node::object(vec![
                ("m_nFormat".into(), Kv3Node::string("PCM16")),
                (
                    "m_nRate".into(),
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::UInt32(44100),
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
                        value: Kv3Value::Int32(loop_start),
                    },
                ),
                (
                    "m_flDuration".into(),
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::Float(duration_secs),
                    },
                ),
                ("m_nSampleCount".into(), Kv3Node { flag: 0, value: Kv3Value::UInt32(frames) }),
                (
                    "m_nStreamingSize".into(),
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::UInt32(tail.len() as u32),
                    },
                ),
            ]);
            let doc = Kv3Document {
                format_guid: [0u8; 16],
                comp_method: 0,
                root: Kv3Node::object(vec![
                    ("_class".into(), Kv3Node::string("CVoiceContainerDefault")),
                    ("m_vSound".into(), vsound),
                ]),
            };
            let ctrl = doc.serialize(false).unwrap();
            let vrf = VrfResource {
                header_version: RESOURCE_HEADER_VERSION,
                resource_version: 0,
                blocks: vec![VrfBlock {
                    tag: *b"CTRL",
                    data: ctrl,
                }],
                trailing_data: tail,
            };
            vrf.serialize().unwrap()
        }

        let stock_ult_loop = synth_pcm_vsnd(36.43, 0);
        let stock_short_vo = synth_pcm_vsnd(1.07, -1);
        let mut inline_data = Vec::new();
        let mut specs = Vec::new();
        for (path, bytes) in [
            ("sounds/abilities/orion/ult_lp.vsnd_c", &stock_ult_loop),
            ("sounds/vo/warden/line_01.vsnd_c", &stock_short_vo),
        ] {
            let off = inline_data.len() as u32;
            inline_data.extend_from_slice(bytes);
            specs.push(VpkDirSpec {
                path: path.into(),
                crc32: crc32(bytes),
                archive_index: VPK_INLINE_ARCHIVE,
                entry_offset: off,
                entry_length: bytes.len() as u32,
            });
        }
        let stock_vpk_bytes = build_vpk_v2_dir(&specs, &inline_data).unwrap();
        let tmp_path = std::env::temp_dir().join(format!(
            "glamour_audio_policy_stock_{}.vpk",
            std::process::id()
        ));
        std::fs::write(&tmp_path, &stock_vpk_bytes).unwrap();
        let stock = VpkArchive::open(&tmp_path).unwrap();

        let policy = SafetyPolicy::default();
        let mut lookup = BTreeMap::new();
        lookup.insert(
            "sounds/glamour/orion/r0/sfx_lg_00.vsnd_c".to_string(),
            "sounds/abilities/orion/ult_lp.vsnd_c".to_string(),
        );
        lookup.insert(
            "sounds/glamour/warden/r0/vo_sm_00.vsnd_c".to_string(),
            "sounds/vo/warden/line_01.vsnd_c".to_string(),
        );

        // 1. Finite non-looping clip (loop_start=-1) on a looping stock ult slot up to 65s -> PASS.
        let mut ok_ult = BTreeMap::new();
        ok_ult.insert(
            "sounds/glamour/orion/r0/sfx_lg_00.vsnd_c".to_string(),
            synth_pcm_vsnd(60.70, -1),
        );
        let rep = validate_hero_files(&policy, &ok_ult, None, Some(&stock), Some(&lookup));
        assert!(rep.passed, "finite 60.7s ult replacement must pass: {:?}", rep.violations);

        // 2. Normal 5.5s voiceline replacing a 1.07s stock line (6.0s floor) -> PASS.
        let mut ok_vo = BTreeMap::new();
        ok_vo.insert(
            "sounds/glamour/warden/r0/vo_sm_00.vsnd_c".to_string(),
            synth_pcm_vsnd(5.49, -1),
        );
        let rep = validate_hero_files(&policy, &ok_vo, None, Some(&stock), Some(&lookup));
        assert!(rep.passed, "5.49s voiceline must pass 6.0s floor: {:?}", rep.violations);

        // 3. 18.27s unmatched one-shot death clip (within 20s one-shot cap) -> PASS.
        let mut ok_death = BTreeMap::new();
        ok_death.insert(
            "sounds/glamour/viscous/r0/vo_lg_00.vsnd_c".to_string(),
            synth_pcm_vsnd(18.27, -1),
        );
        let rep = validate_hero_files(&policy, &ok_death, None, Some(&stock), Some(&lookup));
        assert!(rep.passed, "18.27s one-shot must pass 20s ceiling: {:?}", rep.violations);

        // 4. Infinite loop (loop_start=0) injected onto a non-looping stock one-shot -> MUST BLOCK!
        let mut loop_grief = BTreeMap::new();
        loop_grief.insert(
            "sounds/glamour/warden/r0/vo_sm_00.vsnd_c".to_string(),
            synth_pcm_vsnd(1.0, 0),
        );
        let rep = validate_hero_files(&policy, &loop_grief, None, Some(&stock), Some(&lookup));
        assert!(!rep.passed);
        assert!(
            rep.violations
                .iter()
                .any(|v| v.kind == ViolationKind::AudioLoopMismatch),
            "injecting infinite loop on non-looping cue must block: {:?}",
            rep.violations
        );

        // 5. Over-cap one-shot (25s > 20s) and over-cap ult loop (75s > 65s) -> MUST BLOCK!
        let mut too_long_oneshot = BTreeMap::new();
        too_long_oneshot.insert(
            "sounds/glamour/viscous/r0/vo_lg_00.vsnd_c".to_string(),
            synth_pcm_vsnd(25.0, -1),
        );
        let rep = validate_hero_files(&policy, &too_long_oneshot, None, Some(&stock), Some(&lookup));
        assert!(
            rep.violations.iter().any(|v| v.kind == ViolationKind::AudioTooLong),
            "25s one-shot must fail AudioTooLong"
        );

        let mut too_long_ult = BTreeMap::new();
        too_long_ult.insert(
            "sounds/glamour/orion/r0/sfx_lg_00.vsnd_c".to_string(),
            synth_pcm_vsnd(75.0, -1),
        );
        let rep = validate_hero_files(&policy, &too_long_ult, None, Some(&stock), Some(&lookup));
        assert!(
            rep.violations.iter().any(|v| v.kind == ViolationKind::AudioTooLong),
            "75s ult replacement must fail AudioTooLong"
        );
        let _ = std::fs::remove_file(&tmp_path);
    }

    // =========================================================================
    // Synthetic offline hardening tests (SAF-01..SAF-11 — no Deadlock required)
    // =========================================================================

    fn synth_vrf(blocks: Vec<glamour_vrf::vrf::VrfBlock>, tail: Vec<u8>) -> Vec<u8> {
        VrfResource {
            header_version: glamour_vrf::vrf::RESOURCE_HEADER_VERSION,
            resource_version: 1,
            blocks,
            trailing_data: tail,
        }
        .serialize()
        .unwrap()
    }

    fn synth_kv3(root: Kv3Node) -> Vec<u8> {
        Kv3Document {
            format_guid: [0u8; 16],
            comp_method: 0,
            root,
        }
        .serialize(false)
        .unwrap()
    }

    fn synth_vpk(files: &[(&str, &[u8])]) -> VpkArchive {
        use glamour_vrf::vpk::{VPK_INLINE_ARCHIVE, VpkDirSpec, build_vpk_v2_dir, crc32};

        let mut inline = Vec::new();
        let mut specs = Vec::new();
        for &(path, bytes) in files {
            specs.push(VpkDirSpec {
                path: path.into(),
                crc32: crc32(bytes),
                archive_index: VPK_INLINE_ARCHIVE,
                entry_offset: inline.len() as u32,
                entry_length: bytes.len() as u32,
            });
            inline.extend_from_slice(bytes);
        }
        VpkArchive::from_bytes(build_vpk_v2_dir(&specs, &inline).unwrap()).unwrap()
    }

    #[test]
    fn classified_dependencies_respect_hero_folders() {
        use glamour_vrf::hash::resource_id_hash;
        use glamour_vrf::vrf::{RerEntry, VrfBlock, serialize_rerl};

        let data = |root| synth_vrf(vec![VrfBlock { tag: *b"DATA", data: synth_kv3(root) }], vec![]);
        let model = "models/heroes/rem/rem.vmdl_c";
        let event = "soundevents/hero/familiar.vsndevts_c";
        let heroes = data(Kv3Node::object(vec![
            ("hero_familiar".into(), Kv3Node::object(vec![
                ("m_HeroID".into(), Kv3Node { flag: 0, value: Kv3Value::Int32(1) }),
                ("m_strModelName".into(), Kv3Node::string(model)),
            ])),
            ("hero_atlas".into(), Kv3Node::object(vec![
                ("m_HeroID".into(), Kv3Node { flag: 0, value: Kv3Value::Int32(2) }),
            ])),
        ]));
        let stock = synth_vpk(&[("scripts/heroes.vdata_c", &heroes), (model, &[0]), (event, &[0]),
            ("soundevents/hero/atlas.vsndevts_c", &[0])]);
        let catalog = HeroCatalog::from_stock_vpk(&stock).unwrap();
        let materials = [
            "models/abilities/ATLAS/a.vmat_c", r"models\weapons\Atlas\b.vmat_c",
            "models/abilities/shared/a.vmat_c", "models/weapons/remnant/b.vmat_c",
            "models/abilities/rem/../atlas/a.vmat_c", "models/weapons/rem//a.vmat_c",
            "models/items/a.vmat_c", "models/troopers/a.vmat_c", "maps/a.vmat_c",
            "panorama/hud/a.vmat_c", "models/heroes/atlas/a.vmat_c",
            "models/glamour/atlas/r0/mat_00.vmat_c", "materials/models/heroes/atlas/a.vmat_c",
        ];
        let sounds = [
            "sounds/music/a.vsnd_c", "sounds/UI/a.vsnd_c", "sounds/vo/atlas/a.vsnd_c",
            "sounds/weapons/shared/b.vsnd_c", "sounds/abilities/rem/./a.vsnd_c",
            "sounds/glamour/atlas/r0/vo_sm_000.vsnd_c",
        ];
        let refs = materials.iter().map(|p| RerEntry {
            resource_id: resource_id_hash(p), path: p.to_string(), flags: 0,
        }).collect::<Vec<_>>();
        let root = synth_vrf(vec![VrfBlock {
            tag: *b"RERL", data: serialize_rerl(&refs).unwrap(),
        }], vec![]);
        let events = data(Kv3Node::object(vec![("vsnd_files".into(),
            Kv3Node::array(sounds.into_iter().map(Kv3Node::string).collect()))]));
        let mut pack = synth_vpk(&[(model, &root), (event, &events)]);
        for path in materials.into_iter().chain(sounds).chain([
            "Models/Abilities/Rem/helper.vmdl_c", "models/weapons/familiar/key.vmdl_c",
            "models/weapons/familiar/../atlas/key.vmdl_c", "models/abilities/rem//x.vmdl_c",
            "models/abilities/rem_2/x.vmdl_c", r"models\weapons\ATLAS\x.vmdl_c",
        ]) {
            // The writer refuses traversal, so exercise the classifier on parsed keys directly.
            let path = glamour_vrf::vpk::normalize_path(path);
            let mut entry = stock.entries[model].clone();
            entry.path = path.clone();
            pack.entries.insert(path, entry);
        }
        let cls = classify_vpk(&catalog, &pack).unwrap();
        let hero = &cls.heroes["familiar"];
        assert_eq!(hero.model_files, [
            "models/abilities/rem/helper.vmdl_c", model, "models/weapons/familiar/key.vmdl_c",
        ]);
        assert!(hero.material_files.is_empty());
        assert_eq!(hero.sound_files, [event]);
        assert_eq!(cls.heroes["atlas"].file_count(), 5);
    }

    #[test]
    fn accessory_model_stock_and_visibility_limits() {
        use glamour_vrf::hash::resource_id_hash;
        use glamour_vrf::vrf::{RerEntry, VrfBlock, serialize_rerl};

        let number = |n| Kv3Node { flag: 0, value: Kv3Value::UInt32(n) };
        let model = |width, height, vertices, mask, bones, offset, buffers| {
            let point = |xy, z| Kv3Node::array(vec![
                Kv3Node::double(xy), Kv3Node::double(xy), Kv3Node::double(z),
            ]);
            let scene = Kv3Node::object(vec![
                ("m_vMinBounds".into(), point(0., offset)),
                ("m_vMaxBounds".into(), point(width, offset + height)),
                ("m_drawCalls".into(), Kv3Node::array(vec![Kv3Node::object(vec![
                    ("m_nVertexCount".into(), number(vertices)),
                    ("m_nIndexCount".into(), number(150)),
                ])])),
            ]);
            let mut blocks = vec![
                VrfBlock { tag: *b"MDAT", data: synth_kv3(Kv3Node::object(vec![
                    ("m_sceneObjects".into(), Kv3Node::array(vec![scene])),
                ])) },
                VrfBlock { tag: *b"DATA", data: synth_kv3(Kv3Node::object(vec![
                    ("m_nDefaultMeshGroupMask".into(), number(mask)),
                    ("m_modelSkeleton".into(), Kv3Node::object(vec![
                        ("m_boneScaleParent".into(), Kv3Node::array(vec![Kv3Node::double(1.); bones])),
                    ])),
                ])) },
            ];
            if buffers {
                blocks.push(VrfBlock { tag: *b"MVTX", data: vec![1; 64] });
                blocks.push(VrfBlock { tag: *b"MIDX", data: vec![1; 64] });
            }
            synth_vrf(blocks, vec![])
        };
        let valid = model(10., 10., 100, 1, 1, 0., true);
        let body = model(70., 70., 100, 1, 1, 0., true);
        let policy = SafetyPolicy::default();
        let mut excessive = VrfResource::parse(&valid).unwrap();
        let refs = (0..=policy.max_model_drawcalls).map(|i| {
            let path = format!("models/custom/{i}.vmat");
            RerEntry { resource_id: resource_id_hash(&path), path, flags: 0 }
        }).collect::<Vec<_>>();
        excessive.blocks.push(VrfBlock { tag: *b"RERL", data: serialize_rerl(&refs).unwrap() });
        for path in ["Models/Abilities/rem/a.vmdl_c", "MODELS/WEAPONS/rem/a.vmdl_c"] {
            let stock = synth_vpk(&[(path, &valid)]);
            let check = |bytes, stock| validate_hero_files(
                &policy, &BTreeMap::from([(path.into(), bytes)]), Some(&body), stock, None,
            );
            let good = check(valid.clone(), Some(&stock));
            assert!(good.passed, "{:?}", good.violations);
            assert!(!check(valid.clone(), None).passed);
            let other = synth_vpk(&[("models/other.vmdl_c", &body)]);
            assert!(!check(valid.clone(), Some(&other)).passed);
            let mut padded = VrfResource::parse(&model(10., 1., 100, 1, 1, 0., true)).unwrap();
            let mut mdat = Kv3Document::parse(&padded.blocks[0].data).unwrap();
            let scenes = mdat.root.get_mut("m_sceneObjects").unwrap().as_array_mut().unwrap();
            let mut empty = scenes[0].clone();
            empty.set_field("m_vMaxBounds", Kv3Node::array(vec![Kv3Node::double(10.); 3])).unwrap();
            empty.set_field("m_drawCalls", Kv3Node::array(vec![])).unwrap();
            scenes.push(empty);
            padded.blocks[0].data = mdat.serialize(false).unwrap();
            use ViolationKind::*;
            for (bytes, expected) in [
                (padded.serialize().unwrap(), ModelTooSmall),
                (model(10., 1., 100, 1, 1, 0., true), ModelTooSmall),
                (model(0., 10., 100, 1, 1, 0., true), ModelTooSmall),
                (model(10., 70., 100, 1, 1, 0., true), ModelTooLarge),
                (model(10., 10., 100, 1, 1, 1000., true), ModelInvalidBuffer),
                (model(10., 10., 100, 0, 1, 0., true), ModelEmptyMesh),
                (model(10., 10., 100, 1, 1, 0., false), ModelEmptyMesh),
                (model(10., 10., 1, 1, 1, 0., true), ModelEmptyMesh),
                (model(10., 10., 2_500_001, 1, 1, 0., true), ModelTooComplex),
                (model(10., 10., 100, 1, 4097, 0., true), ModelTooComplex),
                (excessive.serialize().unwrap(), ModelTooComplex),
                (vec![0; glamour_vrf::remap::ACCESSORY_MODEL_SIZE as usize], OversizedBundle),
            ] {
                let report = check(bytes, Some(&stock));
                assert!(report.violations.iter().any(|v| v.kind == expected),
                    "{path}: expected {expected:?}, got {:?}", report.violations);
            }
        }
    }

    #[test]
    fn real_rem_accessories_pass_validation() {
        let (Some(stock), Some(pack)) = (
            env_test_vpk_path("GLAMOUR_TEST_STOCK_VPK"), env_test_vpk_path("GLAMOUR_TEST_FULL_MOD"),
        ) else { return };
        let stock = VpkArchive::open(stock).unwrap();
        let pack = VpkArchive::open(pack).unwrap();
        let catalog = HeroCatalog::from_stock_vpk(&stock).unwrap();
        let mut roots = catalog.get("familiar").unwrap().roots.clone();
        roots.hero_soundevents_c = None;
        roots.vo_soundevents_c = None;
        let body = stock.read_entry(roots.model_vmdl_c.as_ref().unwrap()).unwrap();
        let bundle = glamour_vrf::remap::remap_with_catalog(&stock, &pack, &roots, 0, Some(&catalog)).unwrap();
        assert!(bundle.files.keys().any(|p| p.starts_with("models/abilities/") && p.ends_with(".vmdl_c")));
        let report = validate_hero_files(&SafetyPolicy::default(), &bundle.files, Some(&body), Some(&stock), None);
        assert!(report.passed, "{:?}", report.violations);
    }

    fn synth_mat(
        shader: &str,
        ints: Vec<(&str, i64)>,
        floats: Vec<(&str, f64)>,
        vecs: Vec<(&str, Vec<f64>)>,
        dyn_params: Vec<&str>,
        dyn_tex: Vec<&str>,
    ) -> Vec<u8> {
        let mut fields = vec![("m_shaderName".into(), Kv3Node::string(shader))];
        if !ints.is_empty() {
            fields.push((
                "m_intParams".into(),
                Kv3Node::array(
                    ints.into_iter()
                        .map(|(n, v)| {
                            Kv3Node::object(vec![
                                ("m_name".into(), Kv3Node::string(n)),
                                (
                                    "m_nValue".into(),
                                    Kv3Node {
                                        flag: 0,
                                        value: Kv3Value::Int64(v),
                                    },
                                ),
                            ])
                        })
                        .collect(),
                ),
            ));
        }
        if !floats.is_empty() {
            fields.push((
                "m_floatParams".into(),
                Kv3Node::array(
                    floats
                        .into_iter()
                        .map(|(n, v)| {
                            Kv3Node::object(vec![
                                ("m_name".into(), Kv3Node::string(n)),
                                ("m_flValue".into(), Kv3Node::double(v)),
                            ])
                        })
                        .collect(),
                ),
            ));
        }
        if !vecs.is_empty() {
            fields.push((
                "m_vectorParams".into(),
                Kv3Node::array(
                    vecs.into_iter()
                        .map(|(n, arr)| {
                            Kv3Node::object(vec![
                                ("m_name".into(), Kv3Node::string(n)),
                                (
                                    "m_value".into(),
                                    Kv3Node::array(arr.into_iter().map(Kv3Node::double).collect()),
                                ),
                            ])
                        })
                        .collect(),
                ),
            ));
        }
        if !dyn_params.is_empty() {
            fields.push((
                "m_dynamicParams".into(),
                Kv3Node::array(
                    dyn_params
                        .into_iter()
                        .map(|n| Kv3Node::object(vec![("m_name".into(), Kv3Node::string(n))]))
                        .collect(),
                ),
            ));
        }
        if !dyn_tex.is_empty() {
            fields.push((
                "m_dynamicTextureParams".into(),
                Kv3Node::array(
                    dyn_tex
                        .into_iter()
                        .map(|n| Kv3Node::object(vec![("m_name".into(), Kv3Node::string(n))]))
                        .collect(),
                ),
            ));
        }
        synth_vrf(
            vec![glamour_vrf::vrf::VrfBlock {
                tag: *b"DATA",
                data: synth_kv3(Kv3Node::object(fields)),
            }],
            vec![],
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn synth_pcm_vsnd_custom(
        pcm: Vec<u8>,
        rate: u32,
        channels: u32,
        loop_start: i32,
        duration: f64,
        sample_count: u32,
        streaming_size: u32,
        extra_blocks: Vec<glamour_vrf::vrf::VrfBlock>,
        ctrl_blob: Option<Vec<u8>>,
    ) -> Vec<u8> {
        let mut vs_fields = vec![
            ("m_nFormat".into(), Kv3Node::string("PCM16")),
            (
                "m_nRate".into(),
                Kv3Node {
                    flag: 0,
                    value: Kv3Value::UInt32(rate),
                },
            ),
            (
                "m_nChannels".into(),
                Kv3Node {
                    flag: 0,
                    value: Kv3Value::UInt32(channels),
                },
            ),
            (
                "m_nLoopStart".into(),
                Kv3Node {
                    flag: 0,
                    value: Kv3Value::Int32(loop_start),
                },
            ),
            ("m_flDuration".into(), Kv3Node::double(duration)),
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
        ];
        if let Some(blob) = ctrl_blob {
            vs_fields.push((
                "m_ExtraData".into(),
                Kv3Node {
                    flag: 0,
                    value: Kv3Value::BinaryBlob(blob),
                },
            ));
        }
        let ctrl = synth_kv3(Kv3Node::object(vec![
            ("_class".into(), Kv3Node::string("CVoiceContainerDefault")),
            ("m_vSound".into(), Kv3Node::object(vs_fields)),
        ]));
        let mut blocks = vec![glamour_vrf::vrf::VrfBlock {
            tag: *b"CTRL",
            data: ctrl,
        }];
        blocks.extend(extra_blocks);
        synth_vrf(blocks, pcm)
    }

    #[test]
    fn saf_01_02_03_09_11_extensions_case_vsndevts_nan_dupes_rerl_and_bidi() {
        use crate::validator::sanitize_display_text;
        use glamour_vrf::hash::resource_id_hash;
        use glamour_vrf::vrf::{RerEntry, VrfBlock, serialize_rerl};

        let policy = SafetyPolicy::default();

        // 1. SAF-01: Disallowed extensions rejected with DisallowedAssetType.
        for bad_ext in [
            "panorama/scripts/evil.vjs_c",
            "panorama/layout/evil.vxml_c",
            "particles/evil.vpcf_c",
            "scripts/heroes.vdata_c",
            "models/glamour/nano/r0/payload.bin",
        ] {
            let mut files = BTreeMap::new();
            files.insert(bad_ext.to_string(), vec![0u8; 32]);
            let rep = validate_hero_files(&policy, &files, None, None, None);
            assert!(!rep.passed);
            assert!(
                rep.violations.iter().any(|v| v.kind == ViolationKind::DisallowedAssetType),
                "{bad_ext} must be rejected as DisallowedAssetType, got {:?}",
                rep.violations
            );
        }

        // Uppercase `.VMAT_C` is NOT skipped — evil shader still caught!
        let evil_mat = synth_mat("evil_wallhack.vfx", vec![], vec![], vec![], vec![], vec![]);
        let mut upper = BTreeMap::new();
        upper.insert("models/glamour/nano/r0/MAT_00.VMAT_C".to_string(), evil_mat);
        let rep = validate_hero_files(&policy, &upper, None, None, None);
        assert!(rep.violations.iter().any(|v| v.kind == ViolationKind::MaterialDisallowedShader));

        // SAF-01: `.vsndevts_c` explicitly validated (rejects bad paths, huge volume, NaN; accepts clean).
        let bad_se = synth_vrf(
            vec![VrfBlock {
                tag: *b"DATA",
                data: synth_kv3(Kv3Node::object(vec![(
                    "evil.cue".into(),
                    Kv3Node::object(vec![
                        ("vsnd_files".into(), Kv3Node::string("panorama/scripts/evil.vjs")),
                        ("volume".into(), Kv3Node::double(99.0)),
                        ("pitch".into(), Kv3Node::double(f64::NAN)),
                    ]),
                )])),
            }],
            vec![],
        );
        let mut se_map = BTreeMap::new();
        se_map.insert("soundevents/hero/atlas.vsndevts_c".to_string(), bad_se);
        let se_rep = validate_hero_files(&policy, &se_map, None, None, None);
        assert!(!se_rep.passed);
        assert!(se_rep.violations.iter().any(|v| v.kind == ViolationKind::UnsafeRerlReference));
        assert!(se_rep.violations.iter().any(|v| v.kind == ViolationKind::AudioTooLoud));
        assert!(se_rep.violations.iter().any(|v| v.kind == ViolationKind::CorruptResource));

        let good_se = synth_vrf(
            vec![VrfBlock {
                tag: *b"DATA",
                data: synth_kv3(Kv3Node::object(vec![(
                    "atlas.a1".into(),
                    Kv3Node::object(vec![
                        ("vsnd_files".into(), Kv3Node::string("sounds/glamour/atlas/r0/sfx_sm_000.vsnd")),
                        ("volume".into(), Kv3Node::double(3.0)),
                        ("pitch".into(), Kv3Node::double(1.1)),
                    ]),
                )])),
            }],
            vec![],
        );
        let mut good_se_map = BTreeMap::new();
        good_se_map.insert("soundevents/hero/atlas.vsndevts_c".to_string(), good_se);
        let good_se_rep = validate_hero_files(&policy, &good_se_map, None, None, None);
        assert!(good_se_rep.passed, "valid .vsndevts_c should pass: {:?}", good_se_rep.violations);

        // 2. SAF-02: NaN material opacity & NaN audio duration rejected!
        let nan_mat = synth_mat("pbr.vfx", vec![], vec![("g_flOpacityScale1", f64::NAN)], vec![], vec![], vec![]);
        let mut m = BTreeMap::new();
        m.insert("models/glamour/nano/r0/mat_00.vmat_c".to_string(), nan_mat);
        let r = validate_hero_files(&policy, &m, None, None, None);
        assert!(!r.passed);
        assert!(r.violations.iter().any(|v| v.kind == ViolationKind::CorruptResource));

        let nan_snd = synth_pcm_vsnd_custom(vec![0u8; 1024], 44100, 1, -1, f64::NAN, 512, 1024, vec![], None);
        let mut sm = BTreeMap::new();
        sm.insert("sounds/glamour/nano/r0/sfx_sm_000.vsnd_c".to_string(), nan_snd);
        let sr = validate_hero_files(&policy, &sm, None, None, None);
        assert!(!sr.passed);
        assert!(sr.violations.iter().any(|v| v.kind == ViolationKind::AudioTooLong));

        // 3. SAF-03: Duplicate singleton VRF DATA block & duplicate KV3 object keys rejected!
        let clean_data = synth_kv3(Kv3Node::object(vec![("m_shaderName".into(), Kv3Node::string("pbr.vfx"))]));
        let dup_vrf = synth_vrf(
            vec![
                VrfBlock { tag: *b"DATA", data: clean_data.clone() },
                VrfBlock { tag: *b"DATA", data: clean_data },
            ],
            vec![],
        );
        let mut dm = BTreeMap::new();
        dm.insert("models/glamour/nano/r0/mat_00.vmat_c".to_string(), dup_vrf);
        let dr = validate_hero_files(&policy, &dm, None, None, None);
        assert!(dr.violations.iter().any(|v| v.kind == ViolationKind::UnexpectedVrfBlock));

        let dup_kv3_mat = synth_vrf(
            vec![VrfBlock {
                tag: *b"DATA",
                data: synth_kv3(Kv3Node::object(vec![
                    ("m_shaderName".into(), Kv3Node::string("pbr.vfx")),
                    ("m_shaderName".into(), Kv3Node::string("evil_overlay.vfx")),
                ])),
            }],
            vec![],
        );
        let mut dkm = BTreeMap::new();
        dkm.insert("models/glamour/nano/r0/mat_00.vmat_c".to_string(), dup_kv3_mat);
        let dkr = validate_hero_files(&policy, &dkm, None, None, None);
        assert!(dkr.violations.iter().any(|v| v.kind == ViolationKind::CorruptResource));

        // 4. SAF-09: RERL blocks `_c`-suffixed forbidden extensions & `.` / `//` / `:`!
        for bad_ref in [
            "models/foo/evil.vjs_c",
            "models/foo/evil.vxml_c",
            "models/foo/evil.vsndstck_c",
            "models/./evil.vmat",
            "models//evil.vmat",
            "C:/evil.vmat",
        ] {
            let mat = synth_vrf(
                vec![
                    VrfBlock {
                        tag: *b"RERL",
                        data: serialize_rerl(&[RerEntry {
                            resource_id: resource_id_hash(bad_ref),
                            path: bad_ref.into(),
                            flags: 0,
                        }])
                        .unwrap(),
                    },
                    VrfBlock {
                        tag: *b"DATA",
                        data: synth_kv3(Kv3Node::object(vec![(
                            "m_shaderName".into(),
                            Kv3Node::string("pbr.vfx"),
                        )])),
                    },
                ],
                vec![],
            );
            let mut rm = BTreeMap::new();
            rm.insert("models/glamour/nano/r0/mat_00.vmat_c".to_string(), mat);
            let rr = validate_hero_files(&policy, &rm, None, None, None);
            assert!(
                rr.violations.iter().any(|v| v.kind == ViolationKind::UnsafeRerlReference),
                "RERL path '{bad_ref}' must fail UnsafeRerlReference, got {:?}",
                rr.violations
            );
        }

        // 5. SAF-11: sanitize_display_text strips `&` and Unicode BiDi controls.
        let dirty = "Mo & Krill \u{202E}evil\u{202C}\u{2066}iso\u{2069}\u{200F}\u{061C}<b>hi</b>";
        let clean = sanitize_display_text(dirty, 64);
        assert!(!clean.contains('&'));
        assert!(!clean.contains('\u{202E}'));
        assert!(!clean.contains('\u{2066}'));
        assert!(!clean.contains('\u{200F}'));
        assert!(!clean.contains('\u{061C}'));
        assert!(!clean.contains('<'));
        assert!(clean.contains("Mo"));
        assert!(clean.contains("Krill"));
    }

    #[test]
    fn saf_04_model_zero_indices_overflow_mesh_group_bone_scale_and_vbib_position_spoof() {
        use glamour_vrf::vrf::VrfBlock;

        let policy = SafetyPolicy::default();

        fn mk_mdat(
            min_b: [f64; 3],
            max_b: [f64; 3],
            dcs: Vec<(u64, u64, i64, i64)>, // (v_cnt, i_cnt, vb_h, ib_h)
        ) -> VrfBlock {
            let drawcalls = dcs
                .into_iter()
                .map(|(vc, ic, vbh, ibh)| {
                    Kv3Node::object(vec![
                        ("m_nVertexCount".into(), Kv3Node { flag: 0, value: Kv3Value::UInt64(vc) }),
                        ("m_nIndexCount".into(), Kv3Node { flag: 0, value: Kv3Value::UInt64(ic) }),
                        ("m_nStartIndex".into(), Kv3Node { flag: 0, value: Kv3Value::UInt64(0) }),
                        ("m_nBaseVertex".into(), Kv3Node { flag: 0, value: Kv3Value::Int64(0) }),
                        (
                            "m_vertexBuffers".into(),
                            Kv3Node::array(vec![Kv3Node::object(vec![
                                ("m_hBuffer".into(), Kv3Node { flag: 0, value: Kv3Value::Int32(vbh as i32) }),
                                ("m_nBindOffsetBytes".into(), Kv3Node { flag: 0, value: Kv3Value::Int32(0) }),
                            ])]),
                        ),
                        (
                            "m_indexBuffer".into(),
                            Kv3Node::object(vec![
                                ("m_hBuffer".into(), Kv3Node { flag: 0, value: Kv3Value::Int32(ibh as i32) }),
                                ("m_nBindOffsetBytes".into(), Kv3Node { flag: 0, value: Kv3Value::Int32(0) }),
                            ]),
                        ),
                    ])
                })
                .collect();
            VrfBlock {
                tag: *b"MDAT",
                data: synth_kv3(Kv3Node::object(vec![(
                    "m_sceneObjects".into(),
                    Kv3Node::array(vec![Kv3Node::object(vec![
                        ("m_vMinBounds".into(), Kv3Node::array(min_b.into_iter().map(Kv3Node::double).collect())),
                        ("m_vMaxBounds".into(), Kv3Node::array(max_b.into_iter().map(Kv3Node::double).collect())),
                        ("m_drawCalls".into(), Kv3Node::array(drawcalls)),
                    ])]),
                )])),
            }
        }

        // 1. 0-triangle invisible mesh (`m_nIndexCount == 0`, 1000 vertices) -> ModelEmptyMesh!
        let zero_idx = synth_vrf(vec![mk_mdat([0.0, 0.0, 0.0], [30.0, 30.0, 72.0], vec![(1000, 0, 0, 0)])], vec![]);
        let mut m = BTreeMap::new();
        m.insert("models/glamour/a/a.vmdl_c".into(), zero_idx);
        let r = validate_hero_files(&policy, &m, None, None, None);
        assert!(r.violations.iter().any(|v| v.kind == ViolationKind::ModelEmptyMesh));

        // 2. u64 vertex sum overflow (must NOT panic or wrap to small number!) -> ModelTooComplex!
        let overflow_mdl = synth_vrf(
            vec![mk_mdat(
                [0.0, 0.0, 0.0],
                [30.0, 30.0, 72.0],
                vec![(u64::MAX - 10, 300, 0, 0), (100, 300, 0, 0)],
            )],
            vec![],
        );
        let mut om = BTreeMap::new();
        om.insert("models/glamour/a/a.vmdl_c".into(), overflow_mdl);
        let or = validate_hero_files(&policy, &om, None, None, None);
        assert!(or.violations.iter().any(|v| v.kind == ViolationKind::ModelTooComplex));

        // 3. MVTX/MIDX drawcall referencing OOB handle (vb_h = 5 with only 1 MVTX) -> ModelInvalidBuffer!
        let mvtx_oob = synth_vrf(
            vec![
                mk_mdat([0.0, 0.0, 0.0], [30.0, 30.0, 72.0], vec![(100, 150, 5, 0)]),
                VrfBlock { tag: *b"MVTX", data: vec![1u8; 64] },
                VrfBlock { tag: *b"MIDX", data: vec![1u8; 64] },
            ],
            vec![],
        );
        let mut mv = BTreeMap::new();
        mv.insert("models/glamour/a/a.vmdl_c".into(), mvtx_oob);
        let mvr = validate_hero_files(&policy, &mv, None, None, None);
        assert!(mvr.violations.iter().any(|v| v.kind == ViolationKind::ModelInvalidBuffer));

        // 4. m_nDefaultMeshGroupMask == 0 & extreme skeleton bone scale (0.05) -> blocked!
        let hidden_data = VrfBlock {
            tag: *b"DATA",
            data: synth_kv3(Kv3Node::object(vec![
                ("m_nDefaultMeshGroupMask".into(), Kv3Node { flag: 0, value: Kv3Value::Int64(0) }),
                (
                    "m_modelSkeleton".into(),
                    Kv3Node::object(vec![(
                        "m_boneScaleParent".into(),
                        Kv3Node::array(vec![Kv3Node::double(0.05)]),
                    )]),
                ),
            ])),
        };
        let hidden_mdl = synth_vrf(
            vec![
                hidden_data,
                mk_mdat([0.0, 0.0, 0.0], [30.0, 30.0, 72.0], vec![(100, 150, 0, 0)]),
            ],
            vec![],
        );
        let mut hm = BTreeMap::new();
        hm.insert("models/glamour/a/a.vmdl_c".into(), hidden_mdl);
        let hr = validate_hero_files(&policy, &hm, None, None, None);
        assert!(hr.violations.iter().any(|v| v.kind == ViolationKind::ModelEmptyMesh));
        assert!(hr.violations.iter().any(|v| v.kind == ViolationKind::ModelTooSmall));

        // 5. Spoofed MDAT bounds (claims 0..72 height) vs real uncompressed VBIB float3 POSITION (all at 0..0.1) -> ModelInvalidBuffer!
        let v_cnt = 60u32;
        let stride = 12u32;
        let vdata_len = (v_cnt * stride) as usize;
        let idata_len = (180 * 2) as usize;
        // Layout: 16B header + 24B VB desc + 24B IB desc + 56B attr desc + vdata + idata
        let attr_abs = 16 + 24 + 24;
        let vdata_abs = attr_abs + 56;
        let idata_abs = vdata_abs + vdata_len;
        let mut vbib = vec![0u8; idata_abs + idata_len];
        vbib[0..4].copy_from_slice(&16u32.to_le_bytes()); // vb_off
        vbib[4..8].copy_from_slice(&1u32.to_le_bytes()); // vb_cnt
        vbib[8..12].copy_from_slice(&(40u32 - 8).to_le_bytes()); // ib_off relative to 8 -> 40
        vbib[12..16].copy_from_slice(&1u32.to_le_bytes()); // ib_cnt
        // VB[0] at 16
        vbib[16..20].copy_from_slice(&v_cnt.to_le_bytes());
        vbib[20..24].copy_from_slice(&stride.to_le_bytes());
        vbib[24..28].copy_from_slice(&((attr_abs - 24) as u32).to_le_bytes());
        vbib[28..32].copy_from_slice(&1u32.to_le_bytes()); // attr_cnt = 1
        vbib[32..36].copy_from_slice(&((vdata_abs - 32) as u32).to_le_bytes());
        vbib[36..40].copy_from_slice(&(vdata_len as u32).to_le_bytes());
        // IB[0] at 40
        vbib[40..44].copy_from_slice(&180u32.to_le_bytes());
        vbib[44..48].copy_from_slice(&2u32.to_le_bytes());
        vbib[56..60].copy_from_slice(&((idata_abs - 56) as u32).to_le_bytes());
        vbib[60..64].copy_from_slice(&(idata_len as u32).to_le_bytes());
        // Attr[0] at attr_abs: "POSITION\0...", DXGI_FORMAT=6 (R32G32B32_FLOAT), offset=0
        vbib[attr_abs..attr_abs + 8].copy_from_slice(b"POSITION");
        vbib[attr_abs + 32..attr_abs + 36].copy_from_slice(&6u32.to_le_bytes());
        // All vertices are tiny (0.05 max height), contradicting MDAT 0..72!
        for i in 0..v_cnt as usize {
            let off = vdata_abs + i * 12;
            vbib[off + 8..off + 12].copy_from_slice(&0.05f32.to_le_bytes());
        }
        let spoof_mdl = synth_vrf(
            vec![
                VrfBlock { tag: *b"VBIB", data: vbib },
                mk_mdat([0.0, 0.0, 0.0], [30.0, 30.0, 72.0], vec![(60, 180, 0, 0)]),
            ],
            vec![],
        );
        let mut sm = BTreeMap::new();
        sm.insert("models/glamour/a/a.vmdl_c".into(), spoof_mdl);
        let sr = validate_hero_files(&policy, &sm, None, None, None);
        assert!(
            sr.violations.iter().any(|v| v.kind == ViolationKind::ModelInvalidBuffer),
            "spoofed MDAT bounds vs VBIB POSITION must be caught, got {:?}",
            sr.violations
        );
    }

    #[test]
    fn saf_05_material_shader_prefix_flags_alpha_test_bloom_and_dynamic_params() {
        let policy = SafetyPolicy::default();

        // 1. Disallowed shader prefix `evil/generic.vfx` blocked; `shaders/pbr.vfx` & `citadel/pbr.vfx` allowed.
        for (shader, expect_ok) in [
            ("evil/generic.vfx", false),
            ("../pbr.vfx", false),
            ("shaders/pbr.vfx", true),
            ("citadel/pbr.vfx", true),
        ] {
            let mat = synth_mat(shader, vec![], vec![], vec![], vec![], vec![]);
            let mut m = BTreeMap::new();
            m.insert("models/glamour/a/r0/mat_00.vmat_c".into(), mat);
            let r = validate_hero_files(&policy, &m, None, None, None);
            assert_eq!(r.passed, expect_ok, "shader '{shader}' result mismatch: {:?}", r.violations);
        }

        // 2. F_IGNOREZ, F_DISABLE_Z_WRITE, lowercase f_disable_z_buffering -> MaterialNoZBuffer!
        for flag in ["F_IGNOREZ", "F_DISABLE_Z_WRITE", "f_disable_z_buffering"] {
            let mat = synth_mat("pbr.vfx", vec![(flag, 1)], vec![], vec![], vec![], vec![]);
            let mut m = BTreeMap::new();
            m.insert("models/glamour/a/r0/mat_00.vmat_c".into(), mat);
            let r = validate_hero_files(&policy, &m, None, None, None);
            assert!(r.violations.iter().any(|v| v.kind == ViolationKind::MaterialNoZBuffer));
        }

        // 3. F_TRANSLUCENT=1 without opacity, F_ALPHA_TEST=1 with 0.95, g_flOpacityScale2=0.1 -> MaterialTooTransparent!
        let cases = vec![
            synth_mat("pbr.vfx", vec![("F_TRANSLUCENT", 1)], vec![], vec![], vec![], vec![]),
            synth_mat("pbr.vfx", vec![("F_ALPHA_TEST", 1)], vec![("g_flAlphaTestReference", 0.95)], vec![], vec![], vec![]),
            synth_mat("pbr.vfx", vec![], vec![("g_flOpacityScale2", 0.1)], vec![], vec![], vec![]),
            synth_mat("pbr.vfx", vec![], vec![], vec![("g_vColorTint1", vec![1.0, 1.0, 1.0, 0.05])], vec![], vec![]),
            synth_mat("pbr.vfx", vec![], vec![], vec![], vec!["g_flOpacityScale1"], vec![]),
            synth_mat("pbr.vfx", vec![], vec![], vec![], vec![], vec!["g_tColor"]),
        ];
        for (i, mat) in cases.into_iter().enumerate() {
            let mut m = BTreeMap::new();
            m.insert("models/glamour/a/r0/mat_00.vmat_c".into(), mat);
            let r = validate_hero_files(&policy, &m, None, None, None);
            assert!(
                r.violations.iter().any(|v| v.kind == ViolationKind::MaterialTooTransparent),
                "case {i} must fail MaterialTooTransparent, got {:?}",
                r.violations
            );
        }

        // 4. HDR bloom RGB > 20.0 -> blocked!
        let bloom = synth_mat("pbr.vfx", vec![], vec![], vec![("g_vSelfIllumTint1", vec![50.0, 50.0, 50.0, 1.0])], vec![], vec![]);
        let mut bm = BTreeMap::new();
        bm.insert("models/glamour/a/r0/mat_00.vmat_c".into(), bloom);
        let br = validate_hero_files(&policy, &bm, None, None, None);
        assert!(br.violations.iter().any(|v| v.kind == ViolationKind::MaterialDisallowedShader));
    }

    #[test]
    fn saf_06_07_08_10_audio_burst_spoof_cdr_vtex_png_and_classifier() {
        use crate::audio_cdr::{disarm_vsnd_bytes, trim_trailing_mp3_junk};
        use glamour_vrf::hash::resource_id_hash;
        use glamour_vrf::vpk::{VPK_INLINE_ARCHIVE, VpkDirSpec, build_vpk_v2_dir, crc32};
        use glamour_vrf::vrf::{RerEntry, VrfBlock, serialize_rerl};

        let policy = SafetyPolicy::default();

        // 1. SAF-06: Silence-padded ear-rape burst (3.7s silence + 0.3s full-scale square wave at 8 kHz mono)!
        //    Global RMS ~ -11 dBFS (would bypass whole-clip -2.5 dBFS!), 200ms peak RMS = 0.0 dBFS -> BLOCKED!
        let rate = 8000u32;
        let mut burst_pcm = vec![0u8; 3 * rate as usize * 2]; // 3s silence
        for _ in 0..(rate as usize / 2) {
            // 0.5s full-scale +32767
            burst_pcm.extend_from_slice(&i16::MAX.to_le_bytes());
        }
        let burst_vsnd = synth_pcm_vsnd_custom(
            burst_pcm.clone(),
            rate,
            1,
            -1,
            3.5,
            (burst_pcm.len() / 2) as u32,
            burst_pcm.len() as u32,
            vec![],
            None,
        );
        let mut bm = BTreeMap::new();
        bm.insert("sounds/glamour/a/r0/sfx_sm_000.vsnd_c".into(), burst_vsnd);
        let br = validate_hero_files(&policy, &bm, None, None, None);
        assert!(
            br.violations.iter().any(|v| v.kind == ViolationKind::AudioTooLoud),
            "silence-padded ear-rape burst must fail AudioTooLoud, got {:?}",
            br.violations
        );

        // 2. SAF-06: PCM16 duration spoofing (`m_flDuration = 0.5s` on 25s PCM16 payload) -> AudioTooLong!
        let long_pcm = vec![0u8; 25 * 8000 * 2]; // 25s @ 8kHz mono > 20s ceiling
        let spoof_dur = synth_pcm_vsnd_custom(
            long_pcm.clone(),
            8000,
            1,
            -1,
            0.5,
            (long_pcm.len() / 2) as u32,
            long_pcm.len() as u32,
            vec![],
            None,
        );
        let mut dm = BTreeMap::new();
        dm.insert("sounds/glamour/a/r0/sfx_sm_000.vsnd_c".into(), spoof_dur);
        let dr = validate_hero_files(&policy, &dm, None, None, None);
        assert!(dr.violations.iter().any(|v| v.kind == ViolationKind::AudioTooLong));

        // 3. SAF-06: Unmatched VO cue (`stock_bytes = None`) with `loop_start = 0` -> AudioLoopMismatch!
        let loop_vo = synth_pcm_vsnd_custom(vec![0u8; 1024], 44100, 1, 0, 1.0, 512, 1024, vec![], None);
        let mut lm = BTreeMap::new();
        lm.insert("sounds/glamour/a/r0/vo_sm_000.vsnd_c".into(), loop_vo);
        let lr = validate_hero_files(&policy, &lm, None, None, None);
        assert!(lr.violations.iter().any(|v| v.kind == ViolationKind::AudioLoopMismatch));

        // 4. SAF-06: `.vsnd_c` with malicious RERL -> UnsafeRerlReference!
        let bad_rerl_snd = synth_pcm_vsnd_custom(
            vec![0u8; 1024],
            44100,
            1,
            -1,
            0.5,
            512,
            1024,
            vec![VrfBlock {
                tag: *b"RERL",
                data: serialize_rerl(&[RerEntry {
                    resource_id: resource_id_hash("panorama/scripts/evil.vjs"),
                    path: "panorama/scripts/evil.vjs".into(),
                    flags: 0,
                }])
                .unwrap(),
            }],
            None,
        );
        let mut rm = BTreeMap::new();
        rm.insert("sounds/glamour/a/r0/sfx_sm_000.vsnd_c".into(), bad_rerl_snd);
        let rr = validate_hero_files(&policy, &rm, None, None, None);
        assert!(rr.violations.iter().any(|v| v.kind == ViolationKind::UnsafeRerlReference));

        // 5. SAF-07: PCM16 CDR trims trailing garbage past `m_nStreamingSize` & handles BinaryBlob in CTRL!
        let mut pcm_with_junk = vec![0x10u8; 512];
        pcm_with_junk.extend_from_slice(b"EVIL_TRAILING_GARBAGE_PAYLOAD_12345");
        let dirty_pcm = synth_pcm_vsnd_custom(
            pcm_with_junk,
            44100,
            1,
            -1,
            0.01,
            256,
            512,
            vec![],
            Some(vec![1, 2, 3, 4]),
        );
        let clean_pcm = disarm_vsnd_bytes(&dirty_pcm, 64 * 1024, 20.0).unwrap();
        let clean_vrf = VrfResource::parse(&clean_pcm).unwrap();
        assert_eq!(clean_vrf.trailing_data.len(), 512);
        // Also test trim_trailing_mp3_junk strips ID3v1 after a valid MPEG-1 Layer III frame (128kbps 44.1kHz -> 417B).
        let mut fake_mp3_with_id3v1 = vec![0u8; 417];
        fake_mp3_with_id3v1[0] = 0xFF;
        fake_mp3_with_id3v1[1] = 0xFB; // MPEG1 Layer III, no CRC
        fake_mp3_with_id3v1[2] = 0x90; // 128 kbps, 44100 Hz, pad=0 -> 144*128000/44100 = 417
        let mut id3v1 = vec![0u8; 128];
        id3v1[0..3].copy_from_slice(b"TAG");
        fake_mp3_with_id3v1.extend_from_slice(&id3v1);
        assert_eq!(trim_trailing_mp3_junk(&fake_mp3_with_id3v1).len(), 417);

        // 6. SAF-08: VTEX ExtraDataType 5 + invalid fmt=255 rejected; PNG IHDR mismatch rejected; valid PNG accepted!
        let mut bad_ed5_hdr = vec![0u8; 40 + 12 + 16];
        bad_ed5_hdr[0..2].copy_from_slice(&1u16.to_le_bytes());
        bad_ed5_hdr[20..22].copy_from_slice(&64u16.to_le_bytes());
        bad_ed5_hdr[22..24].copy_from_slice(&64u16.to_le_bytes());
        bad_ed5_hdr[24..26].copy_from_slice(&1u16.to_le_bytes());
        bad_ed5_hdr[26] = 255; // INVALID format!
        bad_ed5_hdr[27] = 1;
        bad_ed5_hdr[32..36].copy_from_slice(&8u32.to_le_bytes()); // extra table at 32+8=40
        bad_ed5_hdr[36..40].copy_from_slice(&1u32.to_le_bytes()); // 1 extra entry
        bad_ed5_hdr[40..44].copy_from_slice(&5u32.to_le_bytes()); // type = 5 (COMPRESSED_MIP_SIZE)
        bad_ed5_hdr[44..48].copy_from_slice(&8u32.to_le_bytes()); // payload at 44+8=52
        bad_ed5_hdr[48..52].copy_from_slice(&16u32.to_le_bytes()); // size = 16
        bad_ed5_hdr[52..56].copy_from_slice(&1u32.to_le_bytes()); // compressed_flag = 1
        bad_ed5_hdr[60..64].copy_from_slice(&1u32.to_le_bytes()); // num_mips = 1
        bad_ed5_hdr[64..68].copy_from_slice(&16u32.to_le_bytes()); // mip0 comp size = 16
        let bad_ed5_vtex = synth_vrf(vec![VrfBlock { tag: *b"DATA", data: bad_ed5_hdr }], vec![0u8; 16]);
        let mut tm = BTreeMap::new();
        tm.insert("models/glamour/a/r0/tex_sm_00.vtex_c".into(), bad_ed5_vtex);
        let tr = validate_hero_files(&policy, &tm, None, None, None);
        assert!(tr.violations.iter().any(|v| v.kind == ViolationKind::TextureCorruptPayload));

        // Build a minimal valid PNG for 32x32 and test both matching (PASS) and mismatched (FAIL) VTEX header!
        fn mk_png(w: u32, h: u32) -> Vec<u8> {
            let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
            let mut ihdr = Vec::new();
            ihdr.extend_from_slice(b"IHDR");
            ihdr.extend_from_slice(&w.to_be_bytes());
            ihdr.extend_from_slice(&h.to_be_bytes());
            ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
            png.extend_from_slice(&13u32.to_be_bytes());
            png.extend_from_slice(&ihdr);
            png.extend_from_slice(&crc32(&ihdr).to_be_bytes());
            // Minimal IDAT chunk
            let idat = b"IDAT\x78\x9c\x03\x00\x00\x00\x00\x01";
            png.extend_from_slice(&((idat.len() - 4) as u32).to_be_bytes());
            png.extend_from_slice(idat);
            png.extend_from_slice(&crc32(idat).to_be_bytes());
            // IEND chunk
            png.extend_from_slice(&0u32.to_be_bytes());
            png.extend_from_slice(b"IEND");
            png.extend_from_slice(&crc32(b"IEND").to_be_bytes());
            png
        }
        let mk_png_vtex = |hdr_w: u16, hdr_h: u16, png_w: u32, png_h: u32| -> Vec<u8> {
            let mut hdr = vec![0u8; 40];
            hdr[0..2].copy_from_slice(&1u16.to_le_bytes());
            hdr[20..22].copy_from_slice(&hdr_w.to_le_bytes());
            hdr[22..24].copy_from_slice(&hdr_h.to_le_bytes());
            hdr[24..26].copy_from_slice(&1u16.to_le_bytes());
            hdr[26] = 16; // PNG_RGBA8888
            hdr[27] = 1;
            synth_vrf(vec![VrfBlock { tag: *b"DATA", data: hdr }], mk_png(png_w, png_h))
        };
        let mut ok_png_m = BTreeMap::new();
        ok_png_m.insert("models/glamour/a/r0/tex_sm_00.vtex_c".into(), mk_png_vtex(32, 32, 32, 32));
        let ok_png_r = validate_hero_files(&policy, &ok_png_m, None, None, None);
        assert!(ok_png_r.passed, "valid PNG VTEX should pass: {:?}", ok_png_r.violations);

        let mut bad_png_m = BTreeMap::new();
        bad_png_m.insert("models/glamour/a/r0/tex_sm_00.vtex_c".into(), mk_png_vtex(32, 32, 1024, 1024));
        let bad_png_r = validate_hero_files(&policy, &bad_png_m, None, None, None);
        assert!(bad_png_r.violations.iter().any(|v| v.kind == ViolationKind::TextureCorruptPayload));

        // 7. SAF-10: classifier hashes external chunks, case-insensitive PAK01_DIR.VPK, `.vmesh_c` recursion, & in-memory VPK!
        let tmp_dir = std::env::temp_dir().join(format!("glamour_saf10_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let vdata = synth_vrf(
            vec![VrfBlock {
                tag: *b"DATA",
                data: synth_kv3(Kv3Node::object(vec![(
                    "hero_alpha".into(),
                    Kv3Node::object(vec![
                        ("m_HeroID".into(), Kv3Node { flag: 0, value: Kv3Value::Int32(1) }),
                        ("m_strModelName".into(), Kv3Node::string("models/heroes/alpha/alpha.vmdl")),
                    ]),
                )])),
            }],
            vec![],
        );
        let mesh_vrf = synth_vrf(
            vec![VrfBlock {
                tag: *b"RERL",
                data: serialize_rerl(&[RerEntry {
                    resource_id: resource_id_hash("models/custom/alpha_custom.vmat"),
                    path: "models/custom/alpha_custom.vmat".into(),
                    flags: 0,
                }])
                .unwrap(),
            }],
            vec![],
        );
        let mdl_vrf = synth_vrf(
            vec![VrfBlock {
                tag: *b"RERL",
                data: serialize_rerl(&[RerEntry {
                    resource_id: resource_id_hash("models/custom/alpha_ext.vmesh"),
                    path: "models/custom/alpha_ext.vmesh".into(),
                    flags: 0,
                }])
                .unwrap(),
            }],
            vec![],
        );
        let mat_vrf = synth_mat("pbr.vfx", vec![], vec![], vec![], vec![], vec![]);
        let mut stock_inline = Vec::new();
        let mut stock_specs = Vec::new();
        for (p, b) in [
            ("scripts/heroes.vdata_c", &vdata),
            ("models/heroes/alpha/alpha.vmdl_c", &mdl_vrf),
        ] {
            let off = stock_inline.len() as u32;
            stock_inline.extend_from_slice(b);
            stock_specs.push(VpkDirSpec {
                path: p.into(),
                crc32: crc32(b),
                archive_index: VPK_INLINE_ARCHIVE,
                entry_offset: off,
                entry_length: b.len() as u32,
            });
        }
        let cat_vpk = VpkArchive::from_bytes(build_vpk_v2_dir(&stock_specs, &stock_inline).unwrap()).unwrap();
        let catalog = HeroCatalog::from_stock_vpk(&cat_vpk).unwrap();

        // Build a multi-chunk VPK with uppercase `PAK01_DIR.VPK` + `PAK01_000.vpk`!
        let mut chunk0 = Vec::new();
        let mut mod_specs = Vec::new();
        for (p, b) in [
            ("models/heroes/alpha/alpha.vmdl_c", &mdl_vrf),
            ("models/custom/alpha_ext.vmesh_c", &mesh_vrf),
            ("models/custom/alpha_custom.vmat_c", &mat_vrf),
        ] {
            let off = chunk0.len() as u32;
            chunk0.extend_from_slice(b);
            mod_specs.push(VpkDirSpec {
                path: p.into(),
                crc32: crc32(b),
                archive_index: 0, // external chunk 000!
                entry_offset: off,
                entry_length: b.len() as u32,
            });
        }
        let dir_bytes = build_vpk_v2_dir(&mod_specs, &[]).unwrap();
        std::fs::write(tmp_dir.join("PAK01_DIR.VPK"), &dir_bytes).unwrap();
        std::fs::write(tmp_dir.join("PAK01_000.vpk"), &chunk0).unwrap();

        let scanned = scan_addons_dir(&catalog, &tmp_dir).unwrap();
        assert_eq!(scanned.len(), 1, "case-insensitive PAK01_DIR.VPK must be scanned");
        let sha_before = scanned[0].vpk_sha256.clone();
        let alpha_sum = scanned[0].heroes.get("alpha").expect("hero alpha must be classified");
        assert!(alpha_sum.model_files.iter().any(|p| p == "models/custom/alpha_ext.vmesh_c"));
        assert!(alpha_sum.material_files.iter().any(|p| p == "models/custom/alpha_custom.vmat_c"));

        // Mutate chunk 000 -> vpk_sha256 MUST change!
        let mut chunk0_mod = chunk0.clone();
        chunk0_mod.push(0xFF);
        std::fs::write(tmp_dir.join("PAK01_000.vpk"), &chunk0_mod).unwrap();
        let scanned2 = scan_addons_dir(&catalog, &tmp_dir).unwrap();
        assert_ne!(sha_before, scanned2[0].vpk_sha256, "mutating external chunk must change vpk_sha256");

        // In-memory untrusted VPK must also classify cleanly via `classify_vpk`!
        let mut mem_inline = Vec::new();
        let mut mem_specs = Vec::new();
        for (p, b) in [
            ("models/heroes/alpha/alpha.vmdl_c", &mdl_vrf),
            ("models/custom/alpha_ext.vmesh_c", &mesh_vrf),
            ("models/custom/alpha_custom.vmat_c", &mat_vrf),
        ] {
            let off = mem_inline.len() as u32;
            mem_inline.extend_from_slice(b);
            mem_specs.push(VpkDirSpec {
                path: p.into(),
                crc32: crc32(b),
                archive_index: VPK_INLINE_ARCHIVE,
                entry_offset: off,
                entry_length: b.len() as u32,
            });
        }
        let mem_vpk = VpkArchive::open_untrusted_inline_from_bytes(
            build_vpk_v2_dir(&mem_specs, &mem_inline).unwrap(),
            1024 * 1024,
        )
        .unwrap();
        let mem_cls = classify_vpk(&catalog, &mem_vpk).unwrap();
        assert!(mem_cls.heroes.contains_key("alpha"));
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn real_deadlock_all_46_heroes_materials_soundevents_and_audio_cdr_calibration() {
        let Some(stock_path) = discover_stock_vpk_path() else {
            return;
        };
        use crate::audio_cdr::disarm_vsnd_bytes;
        use std::collections::BTreeSet;
        use glamour_vrf::vpk::normalize_path;

        let stock = VpkArchive::open(stock_path).unwrap();
        let catalog = HeroCatalog::from_stock_vpk(&stock).unwrap();
        let policy = SafetyPolicy::default();

        // 1. Validate ALL stock hero `.vsndevts_c` files (46+ heroes).
        let mut checked_se = 0usize;
        for (slug, info) in &catalog.heroes {
            for se_p in [&info.roots.hero_soundevents_c, &info.roots.vo_soundevents_c]
                .into_iter()
                .flatten()
            {
                let raw = stock.read_entry(se_p).unwrap();
                let mut m = BTreeMap::new();
                m.insert(se_p.clone(), raw);
                let rep = validate_hero_files(&policy, &m, None, Some(&stock), None);
                assert!(
                    rep.passed,
                    "stock soundevent {slug} ({se_p}) failed validation: {:?}",
                    rep.violations
                );
                checked_se += 1;
            }
        }
        assert!(checked_se >= 45);

        // 2. Validate ALL 340 stock hero `.vmat_c` materials!
        //    Note: 3 stock tiny glow/lens sub-materials (`vindicta_glow`, `bookworm_lens`, `nurse_lens`)
        //    have Valve-authored `g_flOpacityScale1 = 0.231` (< default 0.35 floor); verify EVERY OTHER
        //    material passes default policy and ALL 340 pass with `min_material_opacity = 0.20`!
        let mut hero_mats = BTreeSet::new();
        for info in catalog.heroes.values() {
            let Some(m_p) = info.roots.model_vmdl_c.as_deref() else { continue; };
            let raw = stock.read_entry(m_p).unwrap();
            let vrf = VrfResource::parse(&raw).unwrap();
            for r in vrf.rerl_entries().unwrap() {
                let n = normalize_path(&r.path);
                if n.ends_with(".vmat") {
                    hero_mats.insert(format!("{n}_c"));
                }
            }
        }
        let relaxed_policy = SafetyPolicy {
            min_material_opacity: 0.20,
            ..Default::default()
        };
        let mut default_opacity_only_fails = 0usize;
        for mp in &hero_mats {
            let Ok(raw) = stock.read_entry(mp) else { continue; };
            let mut m = BTreeMap::new();
            m.insert(mp.clone(), raw);
            let rep_relaxed = validate_hero_files(&relaxed_policy, &m, None, Some(&stock), None);
            assert!(
                rep_relaxed.passed,
                "stock hero material {mp} failed calibration even at 0.20 opacity floor: {:?}",
                rep_relaxed.violations
            );
            let rep_def = validate_hero_files(&policy, &m, None, Some(&stock), None);
            if !rep_def.passed {
                assert!(
                    rep_def
                        .violations
                        .iter()
                        .all(|v| v.kind == ViolationKind::MaterialTooTransparent),
                    "stock hero material {mp} failed non-opacity check: {:?}",
                    rep_def.violations
                );
                default_opacity_only_fails += 1;
            }
        }
        assert!(
            default_opacity_only_fails <= 5,
            "unexpected number of stock hero materials failing default opacity: {default_opacity_only_fails}"
        );

        // 3. Real Audio CDR test on a stock MP3 `.vsnd_c` with a `BinaryBlob` in `CTRL`!
        let mut disarmed_mp3_with_blob = 0usize;
        for p in stock
            .entries
            .keys()
            .filter(|k| k.starts_with("sounds/abilities/abrams/") && k.ends_with(".vsnd_c"))
            .take(50)
        {
            let Ok(raw) = stock.read_entry(p) else { continue; };
            let Ok(vrf) = VrfResource::parse(&raw) else { continue; };
            let Some(ctrl) = vrf.blocks.iter().find(|b| &b.tag == b"CTRL") else { continue; };
            let Ok(doc) = Kv3Document::parse(&ctrl.data) else { continue; };
            let fmt = doc
                .root
                .get("m_vSound")
                .and_then(|v| v.get("m_nFormat"))
                .and_then(Kv3Node::as_str);
            if fmt == Some("MP3") {
                let clean = disarm_vsnd_bytes(&raw, 8 * 1024 * 1024, 65.0).unwrap();
                let cvrf = VrfResource::parse(&clean).unwrap();
                let cctrl = cvrf.blocks.iter().find(|b| &b.tag == b"CTRL").unwrap();
                let cdoc = Kv3Document::parse(&cctrl.data).unwrap();
                let new_fmt = cdoc
                    .root
                    .get("m_vSound")
                    .and_then(|v| v.get("m_nFormat"))
                    .and_then(Kv3Node::as_str);
                assert_eq!(
                    new_fmt,
                    Some("PCM16"),
                    "SAF-07: real MP3 {p} (with BinaryBlob in CTRL) must disarm to PCM16!"
                );
                // Also verify small slot forces sanitized MP3 fallback <= max_slot_bytes!
                let small_cap = raw.len() + 4096;
                let fallback = disarm_vsnd_bytes(&raw, small_cap, 65.0).unwrap();
                assert!(fallback.len() <= small_cap);
                disarmed_mp3_with_blob += 1;
                if disarmed_mp3_with_blob >= 5 {
                    break;
                }
            }
        }
        assert!(
            disarmed_mp3_with_blob >= 1,
            "expected at least one real stock MP3 with BinaryBlob in CTRL to verify SAF-07"
        );
        println!(
            "[DIAG] Calibrated 46 heroes: {checked_se} stock soundevents, {} stock materials (only {default_opacity_only_fails} glow/lens <0.35 opacity), {disarmed_mp3_with_blob} real MP3->PCM16 CDR disarms!",
            hero_mats.len()
        );
    }

    #[test]
    fn round2_safety_validator_audio_cdr_and_classifier_regressions() {
        use std::collections::{BTreeSet, HashMap};

        use crate::audio_cdr::disarm_vsnd_bytes;
        use glamour_vrf::hero_catalog::{HeroCatalog, HeroInfo};
        use glamour_vrf::remap::HeroRootPaths;
        use glamour_vrf::vpk::{VPK_INLINE_ARCHIVE, VpkDirSpec, build_vpk_v2_dir, crc32};
        use glamour_vrf::vrf::VrfBlock;

        let policy = SafetyPolicy::default();

        // 1. Standalone .vmesh_c with DATA + MVTX + MIDX must pass (no bogus mdat_count == 0 rejection).
        let mut vb = Vec::new();
        for i in 0..60u32 {
            let (x, y, z) = match i % 3 {
                0 => (0.0f32, 0.0f32, 0.0f32),
                1 => (10.0f32, 0.0f32, 0.0f32),
                _ => (0.0f32, 10.0f32, 10.0f32),
            };
            vb.extend_from_slice(&x.to_le_bytes());
            vb.extend_from_slice(&y.to_le_bytes());
            vb.extend_from_slice(&z.to_le_bytes());
        }
        let mut ib = Vec::new();
        for idx in 0..60u16 {
            ib.extend_from_slice(&idx.to_le_bytes());
        }
        let vmesh_data = synth_kv3(Kv3Node::object(vec![
            (
                "m_sceneObjects".into(),
                Kv3Node::array(vec![Kv3Node::object(vec![
                    (
                        "m_vMinBounds".into(),
                        Kv3Node::array(vec![
                            Kv3Node::double(0.0),
                            Kv3Node::double(0.0),
                            Kv3Node::double(0.0),
                        ]),
                    ),
                    (
                        "m_vMaxBounds".into(),
                        Kv3Node::array(vec![
                            Kv3Node::double(10.0),
                            Kv3Node::double(10.0),
                            Kv3Node::double(10.0),
                        ]),
                    ),
                    (
                        "m_drawCalls".into(),
                        Kv3Node::array(vec![Kv3Node::object(vec![
                            ("m_nVertexCount".into(), Kv3Node { flag: 0, value: Kv3Value::Int32(60) }),
                            ("m_nIndexCount".into(), Kv3Node { flag: 0, value: Kv3Value::Int32(60) }),
                            ("m_nStartIndex".into(), Kv3Node { flag: 0, value: Kv3Value::Int32(0) }),
                            ("m_nBaseVertex".into(), Kv3Node { flag: 0, value: Kv3Value::Int32(0) }),
                            (
                                "m_vertexBuffers".into(),
                                Kv3Node::array(vec![Kv3Node::object(vec![
                                    ("m_hBuffer".into(), Kv3Node { flag: 0, value: Kv3Value::Int32(0) }),
                                    ("m_nBindOffsetBytes".into(), Kv3Node { flag: 0, value: Kv3Value::Int32(0) }),
                                ])]),
                            ),
                            (
                                "m_indexBuffer".into(),
                                Kv3Node::object(vec![
                                    ("m_hBuffer".into(), Kv3Node { flag: 0, value: Kv3Value::Int32(0) }),
                                    ("m_nBindOffsetBytes".into(), Kv3Node { flag: 0, value: Kv3Value::Int32(0) }),
                                ]),
                            ),
                        ])]),
                    ),
                ])]),
            ),
            (
                "m_vertexBuffers".into(),
                Kv3Node::array(vec![Kv3Node::object(vec![
                    ("m_nElementCount".into(), Kv3Node { flag: 0, value: Kv3Value::Int32(60) }),
                    ("m_nElementSizeInBytes".into(), Kv3Node { flag: 0, value: Kv3Value::Int32(12) }),
                    (
                        "m_inputLayoutFields".into(),
                        Kv3Node::array(vec![Kv3Node::object(vec![
                            ("m_pSemanticName".into(), Kv3Node::string("POSITION")),
                            ("m_nOffset".into(), Kv3Node { flag: 0, value: Kv3Value::Int32(0) }),
                            ("m_Format".into(), Kv3Node { flag: 0, value: Kv3Value::Int32(6) }),
                        ])]),
                    ),
                ])]),
            ),
            (
                "m_indexBuffers".into(),
                Kv3Node::array(vec![Kv3Node::object(vec![
                    ("m_nElementCount".into(), Kv3Node { flag: 0, value: Kv3Value::Int32(60) }),
                    ("m_nElementSizeInBytes".into(), Kv3Node { flag: 0, value: Kv3Value::Int32(2) }),
                ])]),
            ),
        ]));
        let vmesh_ok = synth_vrf(
            vec![
                VrfBlock { tag: *b"DATA", data: vmesh_data },
                VrfBlock { tag: *b"MVTX", data: vb },
                VrfBlock { tag: *b"MIDX", data: ib },
            ],
            Vec::new(),
        );
        let mut f_vmesh = BTreeMap::new();
        f_vmesh.insert("models/glamour/nano/r0/mesh_00.vmesh_c".into(), vmesh_ok);
        let rep_vmesh = validate_hero_files(&policy, &f_vmesh, None, None, None);
        assert!(
            rep_vmesh.passed,
            "valid standalone .vmesh_c (DATA+MVTX+MIDX) must pass: {:?}",
            rep_vmesh.violations
        );

        // 2. Non-v4/v5 KV3 DATA block in .vmdl_c must fail closed (never silently pass).
        let bad_vmdl = synth_vrf(
            vec![VrfBlock {
                tag: *b"DATA",
                data: b"VKV\x03not_a_v4_or_v5_kv3_payload_data".to_vec(),
            }],
            Vec::new(),
        );
        let mut f_bad_vmdl = BTreeMap::new();
        f_bad_vmdl.insert("models/heroes/nano/nano.vmdl_c".into(), bad_vmdl);
        let rep_bad_vmdl = validate_hero_files(&policy, &f_bad_vmdl, None, None, None);
        assert!(
            !rep_bad_vmdl.passed,
            "non-v4/v5 KV3 DATA in .vmdl_c must fail closed"
        );

        // 3. .vsndevts_c: 4-element spline curve loudness, volume_falloff_floor_db > 12,
        //    vsnd_file & *field_name* foreign path rejections.
        let se_bad = synth_vrf(
            vec![VrfBlock {
                tag: *b"DATA",
                data: synth_kv3(Kv3Node::object(vec![(
                    "Hero.Loud".into(),
                    Kv3Node::object(vec![
                        (
                            "volume_curve".into(),
                            Kv3Node::array(vec![Kv3Node::array(vec![
                                Kv3Node::double(0.0),
                                Kv3Node::double(99.0),
                                Kv3Node::double(0.0),
                                Kv3Node::double(0.0),
                            ])]),
                        ),
                        ("volume_falloff_floor_db".into(), Kv3Node::double(40.0)),
                        ("vsnd_file".into(), Kv3Node::string("sounds/glamour/haze/r0/sfx_sm_000.vsnd")),
                        ("vsnd_files_field_name".into(), Kv3Node::string("custom_snds")),
                        (
                            "custom_snds".into(),
                            Kv3Node::array(vec![Kv3Node::string("sounds/glamour/atlas/r0/sfx_sm_000.vsnd")]),
                        ),
                    ]),
                )])),
            }],
            Vec::new(),
        );
        let mut f_se = BTreeMap::new();
        f_se.insert("soundevents/hero/nano.vsndevts_c".into(), se_bad);
        let rep_se = validate_hero_files(&policy, &f_se, None, None, None);
        assert!(!rep_se.passed);
        assert!(
            rep_se.violations.iter().any(|v| v.kind == ViolationKind::AudioTooLoud),
            "expected AudioTooLoud from 4-element curve / falloff_floor_db: {:?}",
            rep_se.violations
        );
        assert!(
            rep_se
                .violations
                .iter()
                .filter(|v| v.kind == ViolationKind::UnsafeRerlReference)
                .count()
                >= 2,
            "expected UnsafeRerlReference for both vsnd_file and *field_name*-indirected custom_snds: {:?}",
            rep_se.violations
        );

        // 4. validate_sound catches OOB m_nLoopStart when m_nSampleCount == 0,
        //    and PCM16 CDR enforces max_duration_secs & clamps m_nLoopStart!
        let pcm_1s = vec![0u8; 44_100 * 2]; // 1.0s mono PCM16 @ 44.1kHz (44100 frames)
        let oob_loop_vsnd = synth_pcm_vsnd_custom(
            pcm_1s.clone(),
            44_100,
            1,
            50_000, // OOB (> 44_100 actual frames!)
            1.0,
            0, // m_nSampleCount == 0 previously bypassed loop_start check!
            pcm_1s.len() as u32,
            Vec::new(),
            None,
        );
        let mut f_snd = BTreeMap::new();
        f_snd.insert("sounds/glamour/nano/r0/sfx_sm_000.vsnd_c".into(), oob_loop_vsnd);
        let rep_snd = validate_hero_files(&policy, &f_snd, None, None, None);
        assert!(
            rep_snd.violations.iter().any(|v| v.kind == ViolationKind::AudioCorruptStream),
            "OOB m_nLoopStart with m_nSampleCount == 0 must be rejected: {:?}",
            rep_snd.violations
        );

        let long_pcm = vec![0u8; 44_100 * 2 * 5]; // 5.0s mono PCM16
        let long_pcm_vsnd = synth_pcm_vsnd_custom(
            long_pcm.clone(),
            44_100,
            1,
            999_999,
            1.0, // spoofed short duration
            44_100,
            long_pcm.len() as u32,
            Vec::new(),
            None,
        );
        assert!(
            disarm_vsnd_bytes(&long_pcm_vsnd, 8 * 1024 * 1024, 3.0).is_err(),
            "PCM16 CDR must reject PCM payload exceeding max_duration_secs"
        );
        let disarmed_pcm = disarm_vsnd_bytes(&long_pcm_vsnd, 8 * 1024 * 1024, 10.0).unwrap();
        let dvrf = VrfResource::parse(&disarmed_pcm).unwrap();
        let dctrl = Kv3Document::parse(&dvrf.blocks.iter().find(|b| &b.tag == b"CTRL").unwrap().data).unwrap();
        let mvs = dctrl.root.get("m_vSound").unwrap();
        let as_int = |node: &Kv3Node| match node.value {
            Kv3Value::Int32(v) => Some(v as i64),
            Kv3Value::UInt32(v) => Some(v as i64),
            Kv3Value::Int64(v) => Some(v),
            Kv3Value::UInt64(v) => Some(v as i64),
            _ => None,
        };
        assert_eq!(mvs.get("m_nLoopStart").and_then(as_int), Some(0));
        assert_eq!(mvs.get("m_nSampleCount").and_then(as_int), Some(44_100 * 5));

        // 5. VTEX PNG duplicate IHDR rejection.
        let mut dup_ihdr_png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        for _ in 0..2 {
            dup_ihdr_png.extend_from_slice(&13u32.to_be_bytes());
            dup_ihdr_png.extend_from_slice(b"IHDR");
            dup_ihdr_png.extend_from_slice(&4u32.to_be_bytes()); // w
            dup_ihdr_png.extend_from_slice(&4u32.to_be_bytes()); // h
            dup_ihdr_png.extend_from_slice(&[8, 6, 0, 0, 0]);
            dup_ihdr_png.extend_from_slice(&0u32.to_be_bytes()); // crc
        }
        let mut png_vtex_hdr = vec![0u8; 40];
        png_vtex_hdr[0..2].copy_from_slice(&1u16.to_le_bytes()); // version
        png_vtex_hdr[20..22].copy_from_slice(&4u16.to_le_bytes()); // w
        png_vtex_hdr[22..24].copy_from_slice(&4u16.to_le_bytes()); // h
        png_vtex_hdr[24..26].copy_from_slice(&1u16.to_le_bytes()); // depth
        png_vtex_hdr[26] = 16; // PNG_RGBA8888
        png_vtex_hdr[27] = 1; // num_mips
        let dup_png_vtex = synth_vrf(
            vec![VrfBlock { tag: *b"DATA", data: png_vtex_hdr }],
            dup_ihdr_png,
        );
        let mut f_png = BTreeMap::new();
        f_png.insert("materials/glamour/nano/r0/tex_sm_00.vtex_c".into(), dup_png_vtex);
        let rep_png = validate_hero_files(&policy, &f_png, None, None, None);
        assert!(
            rep_png.violations.iter().any(|v| v.kind == ViolationKind::TextureCorruptPayload),
            "PNG VTEX with duplicate IHDR chunks must be rejected: {:?}",
            rep_png.violations
        );

        // 6. Classifier Pass 2 propagates ownership from classified .vsndevts_c to custom .vsnd_c files.
        let mut cat_heroes = BTreeMap::new();
        cat_heroes.insert(
            "nano".to_string(),
            HeroInfo {
                hero_id: 16,
                key: "hero_nano".into(),
                slug: "nano".into(),
                display_name: "Calico".into(),
                portrait_image: None,
                dev_state: "live".into(),
                roots: HeroRootPaths {
                    slug: "nano".into(),
                    model_vmdl_c: Some("models/heroes/nano/nano.vmdl_c".into()),
                    hero_soundevents_c: Some("soundevents/hero/nano.vsndevts_c".into()),
                    vo_soundevents_c: None,
                },
                dir_prefixes: vec!["models/heroes/nano/".into(), "sounds/abilities/nano/".into()],
            },
        );
        let mut by_id = HashMap::new();
        by_id.insert(16, "nano".to_string());
        let mut asset_owners: HashMap<String, BTreeSet<String>> = HashMap::new();
        asset_owners
            .entry("soundevents/hero/nano.vsndevts_c".into())
            .or_default()
            .insert("nano".into());
        let catalog = HeroCatalog {
            heroes: cat_heroes,
            by_id,
            asset_owners,
        };
        let se_with_custom_snd = synth_vrf(
            vec![VrfBlock {
                tag: *b"DATA",
                data: synth_kv3(Kv3Node::object(vec![(
                    "Hero.Nano.Cast".into(),
                    Kv3Node::object(vec![(
                        "vsnd_files_track_01".into(),
                        Kv3Node::string("sounds/custom_pack/totally_unlabeled_meow.vsnd"),
                    )]),
                )])),
            }],
            Vec::new(),
        );
        let mut inline = Vec::new();
        let mut specs = Vec::new();
        for (p, b) in [
            ("soundevents/hero/nano.vsndevts_c", se_with_custom_snd),
            ("sounds/custom_pack/totally_unlabeled_meow.vsnd_c", vec![0xAA; 64]),
        ] {
            let off = inline.len() as u32;
            inline.extend_from_slice(&b);
            specs.push(VpkDirSpec {
                path: p.into(),
                crc32: crc32(&b),
                archive_index: VPK_INLINE_ARCHIVE,
                entry_offset: off,
                entry_length: b.len() as u32,
            });
        }
        let custom_vpk = VpkArchive::from_bytes(build_vpk_v2_dir(&specs, &inline).unwrap()).unwrap();
        let cls = classify_vpk(&catalog, &custom_vpk).unwrap();
        let nano_slice = cls.heroes.get("nano").expect("nano must own soundevent");
        assert!(
            nano_slice
                .sound_files
                .iter()
                .any(|p| p == "sounds/custom_pack/totally_unlabeled_meow.vsnd_c"),
            "Pass 2 must propagate ownership from soundevents/hero/nano.vsndevts_c to referenced custom .vsnd_c"
        );
    }
}
