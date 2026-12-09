pub mod audio_cdr;
pub mod classifier;
pub mod validator;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("VRF error: {0}")]
    Vrf(#[from] synclock_vrf::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use synclock_vrf::hero_catalog::HeroCatalog;
    use synclock_vrf::kv3_ast::{Kv3Document, Kv3Node, Kv3Value};
    use synclock_vrf::remap::remap_hero_mod;
    use synclock_vrf::sound_switch::HeroSoundSlotPlan;
    use synclock_vrf::vpk::VpkArchive;
    use synclock_vrf::vrf::VrfResource;

    use crate::classifier::{classify_vpk, scan_addons_dir};
    use crate::validator::{SafetyPolicy, ViolationKind, validate_hero_files};

    const DEADLOCK_STOCK_VPK: &str =
        "/mnt/fast/SteamLibrary/steamapps/common/Deadlock/game/citadel/pak01_dir.vpk";
    const DEADLOCK_ADDONS_DIR: &str =
        "/mnt/fast/SteamLibrary/steamapps/common/Deadlock/game/citadel/addons";
    const SWEDISH_CALICO_VPK: &str =
        "/home/random/Projects/GameDev/mods/deadlock/swedish-calico/build/pak01_dir.vpk";
    const ED_EDD_EDDY_VPK: &str =
        "/home/random/Projects/GameDev/mods/deadlock/ed-edd-n-eddy-sfx/dist/ed_edd_n_eddy_sfx_dir.vpk";

    #[test]
    fn real_deadlock_catalog_and_addons_scanner() {
        if !Path::new(DEADLOCK_STOCK_VPK).exists() {
            return;
        }
        let stock = VpkArchive::open(DEADLOCK_STOCK_VPK).unwrap();
        let catalog = HeroCatalog::from_stock_vpk(&stock).unwrap();
        println!("[DIAG] HeroCatalog discovered {} active heroes", catalog.heroes.len());
        assert!(catalog.heroes.len() >= 35);
        assert!(catalog.get("atlas").is_some());
        assert!(catalog.get("nano").is_some());
        assert!(catalog.get("inferno").is_some());

        // Scan real installed addons/ folder (CompLock HUD++ etc. should classify as global-only!).
        if Path::new(DEADLOCK_ADDONS_DIR).exists() {
            let scanned = scan_addons_dir(&catalog, DEADLOCK_ADDONS_DIR).unwrap();
            println!("[DIAG] Scanned {} installed VPKs in addons/", scanned.len());
            if let Some(pak01) = scanned.iter().find(|c| c.vpk_path.ends_with("pak01_dir.vpk")) {
                assert!(
                    pak01.heroes.is_empty(),
                    "CompLock HUD++ pak01_dir.vpk should be global-only, got heroes: {:?}",
                    pak01.heroes.keys().collect::<Vec<_>>()
                );
            }
        }

        // Classify Swedish Calico -> strictly hero `nano`.
        if Path::new(SWEDISH_CALICO_VPK).exists() {
            let calico_vpk = VpkArchive::open(SWEDISH_CALICO_VPK).unwrap();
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
        if Path::new(ED_EDD_EDDY_VPK).exists() {
            let ed_vpk = VpkArchive::open(ED_EDD_EDDY_VPK).unwrap();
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
        if !Path::new(DEADLOCK_STOCK_VPK).exists()
            || !Path::new(SWEDISH_CALICO_VPK).exists()
            || !Path::new(ED_EDD_EDDY_VPK).exists()
        {
            return;
        }
        let stock = VpkArchive::open(DEADLOCK_STOCK_VPK).unwrap();
        let catalog = HeroCatalog::from_stock_vpk(&stock).unwrap();
        let policy = SafetyPolicy::default();

        // 1. Legit Swedish Calico MUST PASS!
        let nano = catalog.get("nano").unwrap();
        let calico_mod = VpkArchive::open(SWEDISH_CALICO_VPK).unwrap();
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
        let ed_mod = VpkArchive::open(ED_EDD_EDDY_VPK).unwrap();
        let se_path = atlas.roots.hero_soundevents_c.as_deref().unwrap();
        let plan = HeroSoundSlotPlan::build(&stock, "atlas", se_path, 4).unwrap();
        let (r0_files, _) = plan.materialize_generation(0, Some(&ed_mod)).unwrap();
        let mut stock_lookup = BTreeMap::new();
        for (stock_logical, stem) in &plan.stock_to_slot_stem {
            stock_lookup.insert(
                format!("sounds/synclock/atlas/r0/{stem}_c"),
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
        cheat_files.insert("models/synclock/nano/r0/mat_00.vmat_c".into(), cheat_mat_bytes);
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

        // 5. Adversarial cheat #3: Oversized >40 MiB bundle -> MUST REJECT!
        let mut big = BTreeMap::new();
        big.insert("models/synclock/nano/r0/dummy.bin".into(), vec![0u8; 41 * 1024 * 1024]);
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
    fn all_stock_hero_models_and_textures_pass_structural_validation() {
        if !Path::new(DEADLOCK_STOCK_VPK).exists() {
            return;
        }
        let stock = VpkArchive::open(DEADLOCK_STOCK_VPK).unwrap();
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
}
