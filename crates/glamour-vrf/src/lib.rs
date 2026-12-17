pub mod hash;
pub mod hero_catalog;
pub mod kv3;
pub mod kv3_ast;
pub mod panorama_patch;
pub mod remap;
pub mod slice_codec;
pub mod sound_switch;
pub mod vpk;
pub mod vrf;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid VPK: {0}")]
    InvalidVpk(String),
    #[error("invalid VRF resource: {0}")]
    InvalidVrf(String),
    #[error("invalid KV3 v5 block: {0}")]
    InvalidKv3(String),
    #[error("VPK entry not found: {0}")]
    EntryNotFound(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Discovers the local Deadlock `game/citadel` directory for dev/integration tests via
/// `DEADLOCK_CITADEL_DIR` or Steam's `libraryfolders.vdf` / standard install locations.
pub fn discover_deadlock_citadel_dir() -> Option<std::path::PathBuf> {
    if let Ok(env_dir) = std::env::var("DEADLOCK_CITADEL_DIR") {
        let p = std::path::PathBuf::from(env_dir.trim());
        let nested = p.join("game/citadel");
        let cand = if nested.join("pak01_dir.vpk").is_file() {
            nested
        } else {
            p
        };
        if cand.join("pak01_dir.vpk").is_file() {
            return Some(cand);
        }
    }

    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    let mut vdf_files: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        let h = std::path::PathBuf::from(home);
        candidates.push(h.join(".local/share/Steam/steamapps/common/Deadlock/game/citadel"));
        candidates.push(h.join(".steam/steam/steamapps/common/Deadlock/game/citadel"));
        candidates.push(h.join(".steam/root/steamapps/common/Deadlock/game/citadel"));
        candidates.push(
            h.join(".var/app/com.valvesoftware.Steam/.local/share/Steam/steamapps/common/Deadlock/game/citadel"),
        );
        vdf_files.push(h.join(".local/share/Steam/steamapps/libraryfolders.vdf"));
        vdf_files.push(h.join(".local/share/Steam/config/libraryfolders.vdf"));
        vdf_files.push(h.join(".steam/steam/steamapps/libraryfolders.vdf"));
        vdf_files.push(h.join(".steam/root/steamapps/libraryfolders.vdf"));
        vdf_files.push(
            h.join(".var/app/com.valvesoftware.Steam/.local/share/Steam/steamapps/libraryfolders.vdf"),
        );
    }
    candidates.push(std::path::PathBuf::from(
        "C:/Program Files (x86)/Steam/steamapps/common/Deadlock/game/citadel",
    ));
    vdf_files.push(std::path::PathBuf::from(
        "C:/Program Files (x86)/Steam/steamapps/libraryfolders.vdf",
    ));
    vdf_files.push(std::path::PathBuf::from(
        "C:/Program Files (x86)/Steam/config/libraryfolders.vdf",
    ));

    for vdf in vdf_files {
        if let Ok(raw) = std::fs::read_to_string(vdf) {
            for line in raw.lines() {
                let trimmed = line.trim();
                let Some(rest) = trimmed.strip_prefix("\"path\"") else {
                    continue;
                };
                let rest = rest.trim_start();
                if let Some(after_q) = rest.strip_prefix('"')
                    && let Some(end) = after_q.find('"')
                {
                    let lib = after_q[..end].replace("\\\\", "\\");
                    if !lib.is_empty() {
                        candidates.push(
                            std::path::PathBuf::from(lib)
                                .join("steamapps/common/Deadlock/game/citadel"),
                        );
                    }
                }
            }
        }
    }

    candidates
        .into_iter()
        .find(|cand| cand.join("pak01_dir.vpk").is_file())
}

pub fn discover_stock_vpk_path() -> Option<std::path::PathBuf> {
    discover_deadlock_citadel_dir().map(|d| d.join("pak01_dir.vpk"))
}

pub fn env_test_vpk_path(var: &str) -> Option<std::path::PathBuf> {
    let raw = std::env::var(var).ok()?;
    let p = std::path::PathBuf::from(raw.trim());
    p.is_file().then_some(p)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use crate::hash::resource_id_hash;
    use crate::kv3::Kv3V5Block;
    use crate::remap::{HeroRootPaths, remap_hero_mod};
    use crate::vpk::{VpkArchive, VpkDirSpec, build_vpk_v2_dir};
    use crate::vrf::VrfResource;
    use crate::{discover_stock_vpk_path, env_test_vpk_path};

    #[test]
    fn vpk_v2_dir_roundtrip_and_zero_md5() {
        let specs = vec![
            VpkDirSpec {
                path: "models/heroes_staging/nano/nano_v2/nano.vmdl_c".into(),
                crc32: 0,
                archive_index: 1,
                entry_offset: 0,
                entry_length: 16 * 1024 * 1024,
            },
            VpkDirSpec {
                path: "soundevents/hero/abrams.vsndevts_c".into(),
                crc32: 0,
                archive_index: 2,
                entry_offset: 0,
                entry_length: 256 * 1024,
            },
        ];
        let dir_bytes = build_vpk_v2_dir(&specs, &[]).unwrap();
        // Verify archive_md5_section_size == 0 (bytes 16..20)
        assert_eq!(u32::from_le_bytes(dir_bytes[16..20].try_into().unwrap()), 0);

        let tmp = std::env::temp_dir().join("glamour_vpk_test_dir.vpk");
        std::fs::write(&tmp, &dir_bytes).unwrap();
        let parsed = VpkArchive::open(&tmp).unwrap();
        let _ = std::fs::remove_file(&tmp);

        assert_eq!(parsed.entries.len(), 2);
        let nano = parsed
            .get("models/heroes_staging/nano/nano_v2/nano.vmdl_c")
            .unwrap();
        assert_eq!(nano.archive_index, 1);
        assert_eq!(nano.entry_length, 16 * 1024 * 1024);
        assert!(nano.preload.is_empty());
    }

    #[test]
    fn real_deadlock_rerl_hash_and_kv3_roundtrip() {
        let Some(stock_path) = discover_stock_vpk_path() else {
            return;
        };
        let stock = VpkArchive::open(stock_path).unwrap();
        for target in [
            "models/heroes_staging/nano/nano_v2/nano.vmdl_c",
            "models/heroes_staging/nano/nano_v2/materials/nanov2_body.vmat_c",
            "soundevents/hero/abrams.vsndevts_c",
            "scripts/heroes.vdata_c",
        ] {
            let raw = stock.read_entry(target).unwrap();
            let vrf = VrfResource::parse(&raw).unwrap();

            // Verify 100% of RERL hashes match MurmurHash64B(path, 0xEDABCDEF).
            for entry in vrf.rerl_entries().unwrap() {
                let computed = resource_id_hash(&entry.path);
                assert_eq!(
                    computed, entry.resource_id,
                    "RERL hash mismatch in {target} for '{}'",
                    entry.path
                );
            }

            // Verify every KV3 v5 block parses cleanly and serializes/reparses with identical strings.
            for blk in &vrf.blocks {
                if Kv3V5Block::is_kv3_v5(&blk.data) {
                    let kv = Kv3V5Block::parse(&blk.data).unwrap();
                    let orig_strings = kv.strings().unwrap();
                    let reser = kv.serialize().unwrap();
                    let kv2 = Kv3V5Block::parse(&reser).unwrap();
                    assert_eq!(orig_strings, kv2.strings().unwrap());
                }
            }

            // Verify VRF round-trip preserves trailing data & blocks cleanly.
            let rebuilt = vrf.serialize().unwrap();
            let reparsed = VrfResource::parse(&rebuilt).unwrap();
            assert_eq!(vrf.blocks.len(), reparsed.blocks.len());
            assert_eq!(vrf.trailing_data, reparsed.trailing_data);
        }
    }

    #[test]
    fn real_deadlock_remap_swedish_calico_and_ed_edd_n_eddy_abrams() {
        let (Some(stock_path), Some(calico_path), Some(ed_path)) = (
            discover_stock_vpk_path(),
            env_test_vpk_path("GLAMOUR_TEST_SKIN_VPK"),
            env_test_vpk_path("GLAMOUR_TEST_SFX_VPK"),
        ) else {
            return;
        };
        let stock = VpkArchive::open(stock_path).unwrap();

        // 1. Remap Swedish Calico (hybrid model + texture swap without custom .vmat_c).
        let calico_mod = VpkArchive::open(calico_path).unwrap();
        let calico_hero = HeroRootPaths {
            slug: "nano".into(),
            model_vmdl_c: Some("models/heroes_staging/nano/nano_v2/nano.vmdl_c".into()),
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        let cal_bundle = remap_hero_mod(&stock, &calico_mod, &calico_hero, 0).unwrap();
        assert!(cal_bundle.model_remapped);
        assert!(
            cal_bundle.materials_slotted >= 2,
            "expected stock body/head/cat materials to be cloned & slotted, got {}",
            cal_bundle.materials_slotted
        );
        assert!(
            cal_bundle.textures_slotted >= 6,
            "expected Swedish Calico textures to be slotted, got {}",
            cal_bundle.textures_slotted
        );

        // Verify rewritten nano.vmdl_c RERL points to models/glamour/nano/r0/mat_XX.vmat
        // and all RERL hashes remain valid!
        let new_model_bytes = cal_bundle
            .files
            .get("models/heroes_staging/nano/nano_v2/nano.vmdl_c")
            .unwrap();
        let new_model = VrfResource::parse(new_model_bytes).unwrap();
        let new_rerl = new_model.rerl_entries().unwrap();
        assert!(
            new_rerl
                .iter()
                .any(|e| e.path.starts_with("models/glamour/nano/r0/mat_"))
        );
        for e in &new_rerl {
            assert_eq!(e.resource_id, resource_id_hash(&e.path));
        }

        // Verify rewritten materials point to models/glamour/nano/r0/tex_{sm,lg,xl}_XX.vtex!
        let mat0_bytes = cal_bundle
            .files
            .get("models/glamour/nano/r0/mat_00.vmat_c")
            .unwrap();
        let mat0 = VrfResource::parse(mat0_bytes).unwrap();
        let mat0_rerl = mat0.rerl_entries().unwrap();
        assert!(
            mat0_rerl
                .iter()
                .any(|e| e.path.starts_with("models/glamour/nano/r0/tex_"))
        );
        for e in &mat0_rerl {
            assert_eq!(e.resource_id, resource_id_hash(&e.path));
        }

        // 2. Remap Abrams slice out of the 6,755-sound Ed Edd n Eddy pack!
        let ed_mod = VpkArchive::open(ed_path).unwrap();
        let abrams_hero = HeroRootPaths {
            slug: "abrams".into(),
            model_vmdl_c: None,
            hero_soundevents_c: Some("soundevents/hero/abrams.vsndevts_c".into()),
            vo_soundevents_c: None,
        };
        let abr_bundle = remap_hero_mod(&stock, &ed_mod, &abrams_hero, 1).unwrap();
        assert!(
            abr_bundle.sounds_slotted >= 20,
            "expected >=20 Abrams sounds isolated from Ed Edd n Eddy pack, got {}",
            abr_bundle.sounds_slotted
        );
        let new_se_bytes = abr_bundle
            .files
            .get("soundevents/hero/abrams.vsndevts_c")
            .unwrap();
        let new_se = VrfResource::parse(new_se_bytes).unwrap();
        let se_strings = new_se.kv3_strings_in(b"DATA").unwrap();
        assert!(
            se_strings
                .iter()
                .any(|s| s.starts_with("sounds/glamour/abrams/r1/sfx_"))
        );
        // Ensure zero unslotted cross-hero sound references leak if replaced
        let mut seen = HashMap::new();
        let mut max_vsnd = 0usize;
        for (k, v) in &abr_bundle.files {
            seen.insert(k.clone(), v.len());
            if k.ends_with(".vsnd_c") {
                max_vsnd = max_vsnd.max(v.len());
            }
        }
        assert!(seen.contains_key("sounds/glamour/abrams/r1/sfx_sm_000.vsnd_c"));

        let max_vtex = cal_bundle
            .files
            .iter()
            .filter(|(k, _)| k.ends_with(".vtex_c"))
            .map(|(_, v)| v.len())
            .max()
            .unwrap_or(0);
        println!(
            "[DIAG] Swedish Calico: model={}B, mats={}, texs={}, max_tex={}B",
            new_model_bytes.len(),
            cal_bundle.materials_slotted,
            cal_bundle.textures_slotted,
            max_vtex
        );
        println!(
            "[DIAG] Abrams EdEddnEddy: se={}B, sounds={}, max_vsnd={}B",
            new_se_bytes.len(),
            abr_bundle.sounds_slotted,
            max_vsnd
        );
    }

    #[test]
    fn real_deadlock_all_hero_soundevents_and_sampled_models_parse_cleanly() {
        let Some(stock_path) = discover_stock_vpk_path() else {
            return;
        };
        let stock = VpkArchive::open(stock_path).unwrap();
        let mut se_count = 0usize;
        let mut vmdl_count = 0usize;
        for path in stock.entries.keys() {
            if path.starts_with("soundevents/hero/") && path.ends_with(".vsndevts_c") {
                let raw = stock.read_entry(path).unwrap();
                let vrf = VrfResource::parse(&raw).unwrap();
                for blk in &vrf.blocks {
                    if Kv3V5Block::is_kv3_v5(&blk.data) {
                        let kv = Kv3V5Block::parse(&blk.data).unwrap();
                        let _ = kv.strings().unwrap();
                    }
                }
                se_count += 1;
            } else if (path.starts_with("models/heroes_wip/")
                || path.starts_with("models/heroes_staging/"))
                && path.ends_with(".vmdl_c")
                && !path.contains("/props/")
                && !path.contains("/weapons/")
                && vmdl_count < 40
            {
                let raw = stock.read_entry(path).unwrap();
                let vrf = VrfResource::parse(&raw).unwrap();
                for entry in vrf.rerl_entries().unwrap() {
                    assert_eq!(
                        resource_id_hash(&entry.path),
                        entry.resource_id,
                        "RERL mismatch in {path} -> {}",
                        entry.path
                    );
                }
                for blk in &vrf.blocks {
                    if Kv3V5Block::is_kv3_v5(&blk.data) {
                        let kv = Kv3V5Block::parse(&blk.data).unwrap();
                        let _ = kv.strings().unwrap();
                    }
                }
                vmdl_count += 1;
            }
        }
        println!("[DIAG] Verified {se_count} hero soundevents and {vmdl_count} hero models!");
        assert!(se_count >= 40);
        assert!(vmdl_count >= 30);
    }

    #[test]
    fn kv3_ast_roundtrips_all_soundstacks_and_hero_soundevents_and_builds_convar_switcher() {
        let Some(stock_path) = discover_stock_vpk_path() else {
            return;
        };
        use crate::kv3_ast::Kv3Document;
        use crate::sound_switch::{
            EIGHT_TRACK_SOUNDSTACK_PATH, HeroSoundSlotPlan, build_convar_8track_soundstack,
        };

        let stock = VpkArchive::open(stock_path).unwrap();
        let mut parsed_stacks = 0usize;
        let mut parsed_hero_se = 0usize;

        for path in stock.entries.keys() {
            let is_stack = path.starts_with("soundstacks/") && path.ends_with(".vsndstck_c");
            let is_se = path.starts_with("soundevents/hero/") && path.ends_with(".vsndevts_c");
            if !is_stack && !is_se {
                continue;
            }
            let raw = stock.read_entry(path).unwrap();
            let vrf = VrfResource::parse(&raw).unwrap();
            let Some(data_blk) = vrf.blocks.iter().find(|b| &b.tag == b"DATA") else {
                continue;
            };
            if !Kv3V5Block::is_kv3_v5(&data_blk.data) {
                continue;
            }
            let doc = Kv3Document::parse(&data_blk.data).unwrap_or_else(|e| {
                panic!("KV3 AST parse failed on {path}: {e}");
            });
            let reser = doc.serialize(true).unwrap();
            let doc2 = Kv3Document::parse(&reser).unwrap();
            assert_eq!(doc.root, doc2.root, "AST roundtrip mismatch on {path}");
            if is_stack {
                parsed_stacks += 1;
            } else {
                parsed_hero_se += 1;
            }
        }
        println!(
            "[DIAG] KV3 AST lossless roundtrip passed on {parsed_stacks} soundstacks and {parsed_hero_se} hero soundevents!"
        );
        assert!(parsed_stacks >= 10);
        assert!(parsed_hero_se >= 40);

        // Build patched 8track soundstack and verify re-parse!
        let patched_8track = build_convar_8track_soundstack(&stock).unwrap();
        let vrf_8 = VrfResource::parse(&patched_8track).unwrap();
        let d8 = vrf_8.blocks.iter().find(|b| &b.tag == b"DATA").unwrap();
        let doc_8 = Kv3Document::parse(&d8.data).unwrap();
        let ops = doc_8
            .root
            .get("citadel_8track_parameters")
            .unwrap()
            .get("operators")
            .unwrap();
        if let crate::kv3_ast::Kv3Value::Array(arr) = &ops.value {
            assert!(
                arr.iter()
                    .any(|o| o.get("name").and_then(|n| n.as_str()) == Some("get_gen_convar"))
            );
            assert!(
                arr.iter()
                    .any(|o| o.get("name").and_then(|n| n.as_str()) == Some("final_track1_field_name"))
            );
            let t1 = arr
                .iter()
                .find(|o| o.get("name").and_then(|n| n.as_str()) == Some("track1_parameters"))
                .unwrap();
            let field_val = t1
                .get("vsnd_files_field_name")
                .or_else(|| {
                    t1.get("operator_variables")
                        .and_then(|ov| ov.get("vsnd_files_field_name"))
                        .and_then(|n| n.get("value").or(Some(n)))
                })
                .and_then(|n| n.as_str());
            assert_eq!(field_val, Some("@final_track1_field_name.output"));
            let op = |name: &str| {
                arr.iter()
                    .find(|node| node.get("name").and_then(|n| n.as_str()) == Some(name))
                    .unwrap()
            };
            let public = op("public").get("operator_variables").unwrap();
            for track in 2..=5 {
                let gate = format!("vsnd_convar_enable_t{track}");
                let default = public.get(&gate).unwrap().get("value").unwrap();
                assert_eq!(default.as_str(), Some("false"));
                let select = op(&format!("final_track{track}_field_name"));
                for (key, expected) in [
                    ("input_switch", format!("@public.{gate}")),
                    ("input1", format!("@public.track_{track}.vsnd_files_field_name")),
                    ("input2", format!("@pick_track{track}_field.output_string")),
                ] {
                    assert_eq!(select.get(key).unwrap().as_str(), Some(expected.as_str()));
                }
                let pick = op(&format!("pick_track{track}_field"));
                assert_eq!(pick.get("input1").unwrap().as_str(), Some("@pick_rN.output"));
                let suffix = pick.get("input2").unwrap().as_str().unwrap();
                for g in 0..4 {
                    assert!(public.get(&format!("vsnd_files_r{g}{suffix}")).is_some());
                }
                let import = op(&format!("track{track}_parameters"));
                let field = import.get("operator_variables").unwrap()
                    .get("vsnd_files_field_name").unwrap().get("value").unwrap();
                assert_eq!(field.as_str().unwrap(), format!("@final_track{track}_field_name.output"));
            }
            for track in 6..=8 {
                assert!(op(&format!("track{track}_parameters")).get("operator_variables").is_none());
            }
        } else {
            panic!("operators is not an array");
        }
        println!(
            "[DIAG] Patched {EIGHT_TRACK_SOUNDSTACK_PATH}: {} bytes",
            patched_8track.len()
        );

        // Build multi-gen Abrams soundevents (r0..r3) and materialize r0=EdEddnEddy, r1=Vanilla!
        let Some(ed_path) = env_test_vpk_path("GLAMOUR_TEST_SFX_VPK") else {
            return;
        };
        let ed_mod = VpkArchive::open(ed_path).unwrap();
        let plan =
            HeroSoundSlotPlan::build(&stock, "abrams", "soundevents/hero/abrams.vsndevts_c", 4)
                .unwrap();
        let (r0_files, r0_modded) = plan.materialize_generation(0, Some(&ed_mod)).unwrap();
        let (r1_files, r1_modded) = plan.materialize_generation(1, None).unwrap();
        assert!(r0_modded >= 20, "expected >=20 modded Abrams sounds in r0, got {r0_modded}");
        assert_eq!(r1_modded, 0);
        assert_eq!(r0_files.len(), r1_files.len());
        println!(
            "[DIAG] Multi-gen Abrams plan: {} unique stock cues, r0_modded={}, se_bytes={}",
            plan.stock_to_slot_stem.len(),
            r0_modded,
            plan.compiled_soundevents.len()
        );
    }

    #[test]
    fn hero_catalog_extracts_verified_portraits_for_active_heroes() {
        let Some(stock_path) = discover_stock_vpk_path() else {
            return;
        };
        let stock = VpkArchive::open(stock_path).unwrap();
        let catalog = crate::hero_catalog::HeroCatalog::from_stock_vpk(&stock).unwrap();
        assert!(catalog.heroes.len() >= 40);

        let mut missing = Vec::new();
        for (slug, info) in &catalog.heroes {
            if let Some(ref portrait) = info.portrait_image {
                let compiled = format!("{}_c", portrait.trim_start_matches("s2r://"));
                assert!(
                    stock.contains(&compiled),
                    "portrait {portrait} for {slug} does not exist in stock VPK"
                );
            } else {
                missing.push(slug.clone());
            }
        }
        println!(
            "[DIAG] HeroCatalog portraits: {}/{} verified (missing: {:?})",
            catalog.heroes.len() - missing.len(),
            catalog.heroes.len(),
            missing
        );
        assert_eq!(
            catalog.get("atlas").and_then(|h| h.portrait_image.as_deref()),
            Some("s2r://panorama/images/heroes/bull_card_psd.vtex")
        );
        assert_eq!(
            catalog.get("nano").and_then(|h| h.portrait_image.as_deref()),
            Some("s2r://panorama/images/heroes/nano_card_psd.vtex")
        );
        assert_eq!(
            catalog.get("orion").and_then(|h| h.portrait_image.as_deref()),
            Some("s2r://panorama/images/heroes/archer_card_psd.vtex")
        );
        assert!(missing.is_empty(), "heroes missing verified portraits: {missing:?}");
    }

    #[test]
    fn hero_catalog_covers_all_hero_soundevents_without_cross_hero_bleed_or_cue_drops() {
        let Some(stock_path) = discover_stock_vpk_path() else {
            return;
        };
        use crate::hero_catalog::HeroCatalog;
        use crate::kv3_ast::Kv3Document;
        use crate::sound_switch::HeroSoundSlotPlan;
        use crate::vpk;
        use std::collections::BTreeSet;

        let stock = VpkArchive::open(stock_path).unwrap();
        let catalog = HeroCatalog::from_stock_vpk(&stock).unwrap();
        assert!(catalog.heroes.len() >= 40);
        // No two heroes may claim the exact same root VPK path (otherwise VirtualVpkBank emits
        // duplicate VPK directory entries).
        {
            let mut seen_models = BTreeSet::new();
            let mut seen_se = BTreeSet::new();
            let mut seen_vo = BTreeSet::new();
            for (slug, info) in &catalog.heroes {
                if let Some(m) = &info.roots.model_vmdl_c {
                    assert!(
                        seen_models.insert(m.clone()),
                        "duplicate model_vmdl_c '{m}' claimed by hero '{slug}'"
                    );
                }
                if let Some(se) = &info.roots.hero_soundevents_c {
                    assert!(
                        seen_se.insert(se.clone()),
                        "duplicate hero_soundevents_c '{se}' claimed by hero '{slug}'"
                    );
                }
                if let Some(vo) = &info.roots.vo_soundevents_c {
                    assert!(
                        seen_vo.insert(vo.clone()),
                        "duplicate vo_soundevents_c '{vo}' claimed by hero '{slug}'"
                    );
                }
            }
        }

        // 1. Newer heroes (`drifter`, `frank`, `priest`) must bind to their own stock soundevents,
        //    never omitting `drifter` or letting `frank`/`priest` steal `warden`.
        assert_eq!(
            catalog.get("drifter").and_then(|h| h.roots.hero_soundevents_c.as_deref()),
            Some("soundevents/hero/drifter.vsndevts_c")
        );
        assert_eq!(
            catalog.get("frank").and_then(|h| h.roots.hero_soundevents_c.as_deref()),
            Some("soundevents/hero/frank.vsndevts_c")
        );
        assert_eq!(
            catalog.get("priest").and_then(|h| h.roots.hero_soundevents_c.as_deref()),
            Some("soundevents/hero/priest.vsndevts_c")
        );
        assert_eq!(
            catalog.get("warden").and_then(|h| h.roots.hero_soundevents_c.as_deref()),
            Some("soundevents/hero/warden.vsndevts_c")
        );

        // 2. Warden dedicated folder assets must belong ONLY to `warden` (never `frank` or `priest`).
        assert_eq!(
            catalog.owners_of("models/heroes_staging/warden/warden.vmdl_c"),
            vec!["warden".to_string()]
        );
        assert_eq!(
            catalog.owners_of("sounds/abilities/warden/warden_a1_cast.vsnd_c"),
            vec!["warden".to_string()]
        );

        // 3. Every active hero with a stock soundevent must map 100% of its unique existing `.vsnd_c`
        //    hero-owned cues in both SFX and VO scripts.
        let mut seen_se = BTreeSet::new();
        let mut startup_cues = BTreeSet::new();
        let mut patched_banks = BTreeSet::new();
        let mut collect_cues = |bank: &VrfResource| {
            for cue in bank.kv3_strings_in(b"DATA").unwrap() {
                let logical = cue.trim_end_matches("_c");
                if logical.ends_with(".vsnd") {
                    startup_cues.insert(logical.to_ascii_lowercase());
                }
            }
        };
        let mut covered_heroes = 0usize;
        for (slug, info) in &catalog.heroes {
            let direct_se = format!("soundevents/hero/{slug}.vsndevts_c");
            if stock.contains(&direct_se) {
                assert_eq!(
                    info.roots.hero_soundevents_c.as_deref(),
                    Some(direct_se.as_str()),
                    "hero '{slug}' must bind directly to existing '{direct_se}'"
                );
            }
            let Some(se_path) = info.roots.hero_soundevents_c.as_deref() else {
                continue;
            };
            covered_heroes += 1;
            assert!(
                seen_se.insert(se_path.to_string()),
                "hero '{slug}' collided on soundevent '{se_path}' with another hero"
            );
            let plan = HeroSoundSlotPlan::build_lazy_for_catalog(&stock, &catalog, slug, se_path, 4)
                .unwrap();
            let mut check_cues = |path: &str, slots: &HeroSoundSlotPlan| {
                patched_banks.insert(path.to_string());
                let raw = stock.read_entry(path).unwrap();
                let vrf = VrfResource::parse(&raw).unwrap();
                let data_blk = vrf.blocks.iter().find(|b| &b.tag == b"DATA").unwrap();
                let doc = Kv3Document::parse(&data_blk.data).unwrap();
                let stock_cues: BTreeSet<_> = doc
                    .collect_strings()
                    .into_iter()
                    .filter_map(|s| {
                        let norm = vpk::normalize_path(&s);
                        let logical = norm.strip_suffix("_c").unwrap_or(&norm);
                        if !logical.ends_with(".vsnd") {
                            return None;
                        }
                        let compiled = format!("{logical}_c");
                        (stock.contains(&compiled) && catalog.owners_of(&compiled).contains(slug))
                            .then(|| logical.to_string())
                    })
                    .collect();
                assert_eq!(
                    slots.stock_to_slot_stem.keys().cloned().collect::<BTreeSet<_>>(),
                    stock_cues,
                    "'{path}' must cover every owned cue and leave other heroes' cues alone"
                );
                let patched = VrfResource::parse(&slots.compiled_soundevents).unwrap();
                collect_cues(&patched);
                for cue in patched.kv3_strings_in(b"DATA").unwrap() {
                    assert!(!stock_cues.contains(&cue), "'{path}' still uses '{cue}' directly");
                }
            };
            check_cues(se_path, &plan);
            if let Some(voice_path) = &info.roots.vo_soundevents_c {
                check_cues(voice_path, plan.voice.as_deref().expect("missing voice plan"));
            }
        }
        for path in stock.entries.keys() {
            if path.ends_with(".vsndevts_c") && !patched_banks.contains(path) {
                collect_cues(&VrfResource::parse(&stock.read_entry(path).unwrap()).unwrap());
            }
        }
        assert!(
            startup_cues.len() < 131_072,
            "{} distinct sound paths exceed Deadlock's startup symbol budget", startup_cues.len()
        );
        assert!(
            covered_heroes >= 44,
            "expected >=44 heroes with verified HeroSoundSlotPlan, got {covered_heroes}"
        );
    }

    // =========================================================================
    // Synthetic offline hardening tests (VRF-01..VRF-17 — no Deadlock required)
    // =========================================================================

    type RawVpkEntrySpec<'a> = (&'a str, &'a str, &'a str, u16, u32, u32, &'a [u8]);

    fn synth_vpk_dir_raw(
        version: u32,
        data_size: u32,
        entries: &[RawVpkEntrySpec<'_>], // (ext, dir, name, archive_idx, offset, len, preload)
        tail_data: &[u8],
    ) -> Vec<u8> {
        let mut tree = Vec::new();
        // Group trivially by emitting each entry in its own ext->dir->name chain (valid VPK tree,
        // also lets tests emit duplicate normalized paths cleanly).
        for &(ext, dir, name, aidx, off, len, preload) in entries {
            tree.extend_from_slice(ext.as_bytes());
            tree.push(0);
            tree.extend_from_slice(dir.as_bytes());
            tree.push(0);
            tree.extend_from_slice(name.as_bytes());
            tree.push(0);
            tree.extend_from_slice(&0u32.to_le_bytes()); // crc
            tree.extend_from_slice(&(preload.len() as u16).to_le_bytes());
            tree.extend_from_slice(&aidx.to_le_bytes());
            tree.extend_from_slice(&off.to_le_bytes());
            tree.extend_from_slice(&len.to_le_bytes());
            tree.extend_from_slice(&crate::vpk::VPK_TERMINATOR.to_le_bytes());
            tree.extend_from_slice(preload);
            tree.push(0); // end files
            tree.push(0); // end dirs
        }
        tree.push(0); // end exts

        let mut out = Vec::new();
        out.extend_from_slice(&crate::vpk::VPK_SIGNATURE.to_le_bytes());
        out.extend_from_slice(&version.to_le_bytes());
        out.extend_from_slice(&(tree.len() as u32).to_le_bytes());
        if version == 2 {
            out.extend_from_slice(&data_size.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
        }
        out.extend_from_slice(&tree);
        out.extend_from_slice(tail_data);
        out
    }

    #[test]
    fn vrf_01_and_10_reject_overlapping_blocks_tiny_file_size_and_nul_rerl() {
        use crate::vrf::{RESOURCE_HEADER_VERSION, RerEntry, VrfBlock, parse_rerl, serialize_rerl};

        // 1. VRF-01: Overlapping blocks aliasing the same payload slice -> rejected before alloc!
        let payload = vec![0xABu8; 4096];
        let block_count = 32u32;
        let table_start = 16usize;
        let data_start = table_start + (block_count as usize) * 12;
        let file_size = data_start + payload.len();
        let mut bomb = Vec::with_capacity(file_size);
        bomb.extend_from_slice(&(file_size as u32).to_le_bytes());
        bomb.extend_from_slice(&RESOURCE_HEADER_VERSION.to_le_bytes());
        bomb.extend_from_slice(&1u16.to_le_bytes());
        bomb.extend_from_slice(&8u32.to_le_bytes());
        bomb.extend_from_slice(&block_count.to_le_bytes());
        for i in 0..block_count as usize {
            let entry_pos = table_start + i * 12;
            let rel_off = (data_start - (entry_pos + 4)) as u32;
            bomb.extend_from_slice(b"DATA");
            bomb.extend_from_slice(&rel_off.to_le_bytes());
            bomb.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        }
        bomb.extend_from_slice(&payload);
        let err = VrfResource::parse(&bomb).unwrap_err().to_string();
        assert!(
            err.contains("overlapping") || err.contains("cumulative"),
            "expected overlap/cumulative rejection, got: {err}"
        );

        // 2. VRF-10: file_size < 16 rejected.
        let mut tiny_fs = vec![0u8; 32];
        tiny_fs[0..4].copy_from_slice(&8u32.to_le_bytes()); // file_size = 8 < 16
        tiny_fs[4..6].copy_from_slice(&RESOURCE_HEADER_VERSION.to_le_bytes());
        assert!(VrfResource::parse(&tiny_fs).is_err());

        // 3. VRF-10: serialize_rerl rejects NUL bytes.
        assert!(
            serialize_rerl(&[RerEntry {
                resource_id: 0,
                path: "models/foo\0bar.vmat".into(),
                flags: 0,
            }])
            .is_err()
        );

        // 4. VRF-10: rerl_entries inspects ALL RERL blocks & rewrite_resource_paths normalizes keys.
        let r1 = serialize_rerl(&[RerEntry {
            resource_id: resource_id_hash("models/a.vmat"),
            path: "models/A.vmat".into(),
            flags: 0,
        }])
        .unwrap();
        let r2 = serialize_rerl(&[RerEntry {
            resource_id: resource_id_hash("models/b.vmat"),
            path: "models\\b.vmat".into(),
            flags: 0,
        }])
        .unwrap();
        let mut vrf = VrfResource {
            header_version: RESOURCE_HEADER_VERSION,
            resource_version: 1,
            blocks: vec![
                VrfBlock {
                    tag: *b"RERL",
                    data: r1,
                },
                VrfBlock {
                    tag: *b"RERL",
                    data: r2,
                },
            ],
            trailing_data: Vec::new(),
        };
        assert_eq!(vrf.rerl_entries().unwrap().len(), 2);
        let mut map = HashMap::new();
        map.insert("MODELS\\A.VMAT".to_string(), "models/glamour/x/r0/mat_00.vmat".to_string());
        map.insert("models/b.vmat".to_string(), "models/glamour/x/r0/mat_01.vmat".to_string());
        assert_eq!(vrf.rewrite_resource_paths(&map).unwrap(), 2);
        let after = vrf.rerl_entries().unwrap();
        assert_eq!(after[0].path, "models/glamour/x/r0/mat_00.vmat");
        assert_eq!(after[0].resource_id, resource_id_hash("models/glamour/x/r0/mat_00.vmat"));
        assert_eq!(after[1].path, "models/glamour/x/r0/mat_01.vmat");
        assert!(parse_rerl(&vrf.blocks[1].data).is_ok());
    }

    #[test]
    fn vrf_02_05_and_17_vpk_untrusted_in_memory_overlap_dupes_data_size_and_builder() {
        use crate::vpk::{MAX_UNTRUSTED_VPK_ENTRIES, VPK_INLINE_ARCHIVE, crc32};

        // 1. VRF-02: from_bytes and open_untrusted_inline_from_bytes round-trip cleanly without disk.
        let p1 = b"hello world vpk payload 1";
        let p2 = b"second payload bytes";
        let mut inline = Vec::new();
        inline.extend_from_slice(p1);
        let off2 = inline.len() as u32;
        inline.extend_from_slice(p2);
        let valid_vpk = build_vpk_v2_dir(
            &[
                VpkDirSpec {
                    path: "models/hero/a.vtex_c".into(),
                    crc32: crc32(p1),
                    archive_index: VPK_INLINE_ARCHIVE,
                    entry_offset: 0,
                    entry_length: p1.len() as u32,
                },
                VpkDirSpec {
                    path: "models/hero/b.vtex_c".into(),
                    crc32: crc32(p2),
                    archive_index: VPK_INLINE_ARCHIVE,
                    entry_offset: off2,
                    entry_length: p2.len() as u32,
                },
            ],
            &inline,
        )
        .unwrap();
        let mem = VpkArchive::from_bytes(valid_vpk.clone()).unwrap();
        assert_eq!(mem.read_entry("models/hero/a.vtex_c").unwrap(), p1);
        assert_eq!(mem.read_entry("models/hero/b.vtex_c").unwrap(), p2);
        let untrusted =
            VpkArchive::open_untrusted_inline_from_bytes(valid_vpk.clone(), 1024 * 1024).unwrap();
        assert_eq!(untrusted.read_entry("models/hero/a.vtex_c").unwrap(), p1);

        // 2. Overlapping inline ranges -> rejected!
        let overlap_vpk = synth_vpk_dir_raw(
            2,
            64,
            &[
                ("vtex_c", "models/hero", "a", VPK_INLINE_ARCHIVE, 0, 40, &[]),
                ("vtex_c", "models/hero", "b", VPK_INLINE_ARCHIVE, 20, 40, &[]),
            ],
            &[0u8; 64],
        );
        assert!(VpkArchive::open_untrusted_inline_from_bytes(overlap_vpk, 1024 * 1024).is_err());

        // 3. Case-insensitive duplicate paths -> rejected!
        let dupe_vpk = synth_vpk_dir_raw(
            2,
            20,
            &[
                ("vtex_c", "models/Hero", "A", VPK_INLINE_ARCHIVE, 0, 10, &[]),
                ("vtex_c", "models/hero", "a", VPK_INLINE_ARCHIVE, 10, 10, &[]),
            ],
            &[0u8; 20],
        );
        assert!(VpkArchive::open_untrusted_inline_from_bytes(dupe_vpk, 1024 * 1024).is_err());

        // 4. Raw entry count > MAX_UNTRUSTED_VPK_ENTRIES rejected before dedup.
        let many_specs: Vec<RawVpkEntrySpec<'_>> = (0..=MAX_UNTRUSTED_VPK_ENTRIES)
            .map(|_| ("bin", "a", "dup", VPK_INLINE_ARCHIVE, 0, 0, &[][..]))
            .collect();
        let many_vpk = synth_vpk_dir_raw(2, 0, &many_specs, &[]);
        assert!(VpkArchive::open_untrusted_inline_from_bytes(many_vpk, 4 * 1024 * 1024).is_err());

        // 5. VPK v2 data_size respected (aliasing MD5/signature section past data_size rejected!).
        let mut alias_md5 = synth_vpk_dir_raw(
            2,
            10, // data_size = 10
            &[("vtex_c", "models/hero", "a", VPK_INLINE_ARCHIVE, 0, 20, &[])],
            &[0u8; 32], // extra 22 bytes are past data_size (MD5/sig section)
        );
        assert!(VpkArchive::open_untrusted_inline_from_bytes(alias_md5.clone(), 1024 * 1024).is_err());
        alias_md5.clear();

        // 6. Unsafe paths with `:` and `//` rejected!
        let colon_vpk = synth_vpk_dir_raw(
            2,
            4,
            &[("vtex_c", "C:/evil", "a", VPK_INLINE_ARCHIVE, 0, 4, &[])],
            &[0u8; 4],
        );
        assert!(VpkArchive::open_untrusted_inline_from_bytes(colon_vpk, 1024 * 1024).is_err());
        let empty_seg_vpk = synth_vpk_dir_raw(
            2,
            4,
            &[("vtex_c", "models//hero", "a", VPK_INLINE_ARCHIVE, 0, 4, &[])],
            &[0u8; 4],
        );
        assert!(VpkArchive::open_untrusted_inline_from_bytes(empty_seg_vpk, 1024 * 1024).is_err());

        // 7. VRF-05: build_vpk_v2_dir rejects trailing slash, NUL, duplicates, and OOB inline.
        assert!(
            build_vpk_v2_dir(
                &[VpkDirSpec {
                    path: "models/hero/".into(),
                    crc32: 0,
                    archive_index: VPK_INLINE_ARCHIVE,
                    entry_offset: 0,
                    entry_length: 0,
                }],
                &[]
            )
            .is_err()
        );
        assert!(
            build_vpk_v2_dir(
                &[VpkDirSpec {
                    path: "models/he\0ro.vtex_c".into(),
                    crc32: 0,
                    archive_index: VPK_INLINE_ARCHIVE,
                    entry_offset: 0,
                    entry_length: 0,
                }],
                &[]
            )
            .is_err()
        );
        assert!(
            build_vpk_v2_dir(
                &[
                    VpkDirSpec {
                        path: "models/Hero/a.vtex_c".into(),
                        crc32: 0,
                        archive_index: VPK_INLINE_ARCHIVE,
                        entry_offset: 0,
                        entry_length: 0,
                    },
                    VpkDirSpec {
                        path: "models/hero/a.vtex_c".into(),
                        crc32: 0,
                        archive_index: VPK_INLINE_ARCHIVE,
                        entry_offset: 0,
                        entry_length: 0,
                    },
                ],
                &[]
            )
            .is_err()
        );
        assert!(
            build_vpk_v2_dir(
                &[VpkDirSpec {
                    path: "models/hero/a.vtex_c".into(),
                    crc32: 0,
                    archive_index: VPK_INLINE_ARCHIVE,
                    entry_offset: 5,
                    entry_length: 10,
                }],
                &[0u8; 8]
            )
            .is_err()
        );

        // 8. VRF-17: read_entry checks file length before allocating 200 MiB on corrupt VPK.
        let huge_claim = synth_vpk_dir_raw(
            1,
            0,
            &[("vtex_c", "models", "huge", VPK_INLINE_ARCHIVE, 0, 200 * 1024 * 1024, &[])],
            &[0u8; 16],
        );
        let tmp = std::env::temp_dir().join(format!("glamour_vrf17_{}.vpk", std::process::id()));
        std::fs::write(&tmp, &huge_claim).unwrap();
        let opened = VpkArchive::open(&tmp).unwrap();
        let err = opened.read_entry("models/huge.vtex_c").unwrap_err();
        let _ = std::fs::remove_file(&tmp);
        assert!(err.to_string().contains("exceeds file length"), "unexpected err: {err}");
    }

    #[test]
    fn vrf_03_04_13_14_kv3_blobs_aux_node_cap_lz4_zstd_bombs_and_rewrite() {
        use crate::kv3::{KV3_V5_HEADER_SIZE, KV3_V5_MAGIC};
        use crate::kv3_ast::{Kv3Document, Kv3Node, Kv3Value};

        // 1. VRF-13: BinaryBlob round-trip (empty, small, and >32 KiB multi-frame!) in BOTH raw & LZ4.
        let big_blob: Vec<u8> = (0..40_000usize).map(|i| ((i * 31 + 7) & 0xFF) as u8).collect();
        let doc = Kv3Document {
            format_guid: [0x42u8; 16],
            comp_method: 0,
            root: Kv3Node::object(vec![
                ("empty_blob".into(), Kv3Node { flag: 0, value: Kv3Value::BinaryBlob(Vec::new()) }),
                ("small_blob".into(), Kv3Node { flag: 0, value: Kv3Value::BinaryBlob(vec![1, 2, 3, 4, 5, 6]) }),
                ("big_blob".into(), Kv3Node { flag: 0, value: Kv3Value::BinaryBlob(big_blob.clone()) }),
                ("label".into(), Kv3Node::string("ok")),
            ]),
        };
        for use_lz4 in [false, true] {
            let enc = doc.serialize(use_lz4).unwrap();
            let dec = Kv3Document::parse(&enc).unwrap();
            assert_eq!(doc.root, dec.root, "BinaryBlob round-trip mismatch (use_lz4={use_lz4})");
        }
        // Also test Zstd (`comp = 2`) BinaryBlob decode path offline!
        {
            let raw_kv3 = doc.serialize(false).unwrap();
            let b1_u = u32::from_le_bytes(raw_kv3[72..76].try_into().unwrap()) as usize;
            let b2_u = u32::from_le_bytes(raw_kv3[80..84].try_into().unwrap()) as usize;
            let b1_raw = &raw_kv3[KV3_V5_HEADER_SIZE..KV3_V5_HEADER_SIZE + b1_u];
            let b2_raw = &raw_kv3[KV3_V5_HEADER_SIZE + b1_u..KV3_V5_HEADER_SIZE + b1_u + b2_u];
            let tail = &raw_kv3[KV3_V5_HEADER_SIZE + b1_u + b2_u..];
            let blobs_raw = &tail[..tail.len() - 4];
            let c1 = zstd::bulk::compress(b1_raw, 3).unwrap();
            let c2 = zstd::bulk::compress(b2_raw, 3).unwrap();
            let cblobs = zstd::bulk::compress(blobs_raw, 3).unwrap();
            let mut zhdr = raw_kv3[..KV3_V5_HEADER_SIZE].to_vec();
            zhdr[20..24].copy_from_slice(&2u32.to_le_bytes()); // comp = Zstd
            let c_tot = (c1.len() + c2.len() + cblobs.len()) as u32;
            zhdr[52..56].copy_from_slice(&c_tot.to_le_bytes());
            zhdr[76..80].copy_from_slice(&(c1.len() as u32).to_le_bytes());
            zhdr[84..88].copy_from_slice(&(c2.len() as u32).to_le_bytes());
            let mut zblock = zhdr;
            zblock.extend_from_slice(&c1);
            zblock.extend_from_slice(&c2);
            zblock.extend_from_slice(&cblobs);
            zblock.extend_from_slice(&0xFF_EE_DD_00u32.to_le_bytes());
            let dec_z = Kv3Document::parse(&zblock).unwrap();
            assert_eq!(doc.root, dec_z.root, "Zstd BinaryBlob decode mismatch");
        }
        // Also test Valve resourcecompiler's Zstd (`comp = 2`) 0-byte BinaryBlob frame (count_blobs=1, blobs_bytes=0, non-empty Zstd empty frame).
        {
            let empty_blob_doc = Kv3Document {
                format_guid: [0x42u8; 16],
                comp_method: 0,
                root: Kv3Node::object(vec![
                    ("empty_only".into(), Kv3Node { flag: 0, value: Kv3Value::BinaryBlob(Vec::new()) }),
                ]),
            };
            let raw_kv3 = empty_blob_doc.serialize(false).unwrap();
            let b1_u = u32::from_le_bytes(raw_kv3[72..76].try_into().unwrap()) as usize;
            let b2_u = u32::from_le_bytes(raw_kv3[80..84].try_into().unwrap()) as usize;
            let b1_raw = &raw_kv3[KV3_V5_HEADER_SIZE..KV3_V5_HEADER_SIZE + b1_u];
            let b2_raw = &raw_kv3[KV3_V5_HEADER_SIZE + b1_u..KV3_V5_HEADER_SIZE + b1_u + b2_u];
            let c1 = zstd::bulk::compress(b1_raw, 3).unwrap();
            let c2 = zstd::bulk::compress(b2_raw, 3).unwrap();
            let cblobs = zstd::bulk::compress(&[], 3).unwrap();
            assert!(!cblobs.is_empty());
            let mut zhdr = raw_kv3[..KV3_V5_HEADER_SIZE].to_vec();
            zhdr[20..24].copy_from_slice(&2u32.to_le_bytes());
            let c_tot = (c1.len() + c2.len() + cblobs.len()) as u32;
            zhdr[52..56].copy_from_slice(&c_tot.to_le_bytes());
            zhdr[76..80].copy_from_slice(&(c1.len() as u32).to_le_bytes());
            zhdr[84..88].copy_from_slice(&(c2.len() as u32).to_le_bytes());
            let mut zblock = zhdr;
            zblock.extend_from_slice(&c1);
            zblock.extend_from_slice(&c2);
            zblock.extend_from_slice(&cblobs);
            zblock.extend_from_slice(&0xFF_EE_DD_00u32.to_le_bytes());
            let dec_z = Kv3Document::parse(&zblock).unwrap();
            assert_eq!(empty_blob_doc.root, dec_z.root, "Zstd 0-byte BinaryBlob frame must decode cleanly");
        }

        // Also test NUL rejection in strings & duplicate-key detection.
        let bad_nul = Kv3Document {
            format_guid: [0u8; 16],
            comp_method: 0,
            root: Kv3Node::object(vec![("k".into(), Kv3Node::string("a\0b"))]),
        };
        assert!(bad_nul.serialize(false).is_err());

        let dup_doc = Kv3Document {
            format_guid: [0u8; 16],
            comp_method: 0,
            root: Kv3Node::object(vec![
                ("nested".into(), Kv3Node::object(vec![
                    ("x".into(), Kv3Node::bool(true)),
                    ("x".into(), Kv3Node::bool(false)),
                ])),
            ]),
        };
        assert!(dup_doc.has_duplicate_keys());
        assert!(!doc.has_duplicate_keys());

        // 2. VRF-04: Forged LZ4 32 MiB header on tiny compressed payload rejected immediately!
        let mut forged_lz4 = vec![0u8; KV3_V5_HEADER_SIZE + 16];
        forged_lz4[0..4].copy_from_slice(&KV3_V5_MAGIC);
        forged_lz4[20..24].copy_from_slice(&1u32.to_le_bytes()); // comp = LZ4
        forged_lz4[72..76].copy_from_slice(&(32u32 * 1024 * 1024).to_le_bytes()); // b1_u = 32 MiB
        forged_lz4[76..80].copy_from_slice(&8u32.to_le_bytes()); // b1_c = 8 B -> 4,194,304x ratio!
        forged_lz4[80..84].copy_from_slice(&8u32.to_le_bytes()); // b2_u = 8 B
        forged_lz4[84..88].copy_from_slice(&8u32.to_le_bytes()); // b2_c = 8 B
        let err = Kv3V5Block::parse(&forged_lz4).unwrap_err().to_string();
        assert!(err.contains("ratio") || err.contains("LZ4"), "unexpected err: {err}");

        // Forged Zstd 32 MiB header on tiny payload rejected by streaming decoder without OOM!
        let tiny_zstd = zstd::bulk::compress(b"tiny", 3).unwrap();
        let mut forged_zstd = vec![0u8; KV3_V5_HEADER_SIZE];
        forged_zstd[0..4].copy_from_slice(&KV3_V5_MAGIC);
        forged_zstd[20..24].copy_from_slice(&2u32.to_le_bytes()); // comp = Zstd
        forged_zstd[72..76].copy_from_slice(&(32u32 * 1024 * 1024).to_le_bytes());
        forged_zstd[76..80].copy_from_slice(&(tiny_zstd.len() as u32).to_le_bytes());
        forged_zstd[80..84].copy_from_slice(&0u32.to_le_bytes());
        forged_zstd[84..88].copy_from_slice(&0u32.to_le_bytes());
        forged_zstd.extend_from_slice(&tiny_zstd);
        assert!(Kv3V5Block::parse(&forged_zstd).is_err());

        // 3. VRF-03: TY_ARRAY_TYPED_AUX node cap bomb (2,500 arrays x 255 aux u8 = 637,500 > 500,000)!
        let n_arrs = 2500usize;
        let elem_per = 255usize;
        let aux_bytes = vec![0u8; n_arrs * elem_per];
        let mut b1 = aux_bytes.clone();
        let str_bytes_len = b1.len();
        while !b1.len().is_multiple_of(4) {
            b1.push(0);
        }
        b1.extend_from_slice(&0u32.to_le_bytes()); // num_strings = 0

        let mut b2 = Vec::new();
        let b1_stream = vec![elem_per as u8; n_arrs];
        b2.extend_from_slice(&b1_stream);
        while !b2.len().is_multiple_of(4) {
            b2.push(0);
        }
        b2.extend_from_slice(&(n_arrs as u32).to_le_bytes()); // outer array len
        let mut types = Vec::with_capacity(1 + n_arrs * 2);
        types.push(0x08u8); // TY_ARRAY
        for _ in 0..n_arrs {
            types.push(0x19u8); // TY_ARRAY_TYPED_AUX
            types.push(0x17u8); // TY_UINT8
        }
        b2.extend_from_slice(&types);
        b2.extend_from_slice(&0xFF_EE_DD_00u32.to_le_bytes());

        let mut hdr = vec![0u8; KV3_V5_HEADER_SIZE];
        hdr[0..4].copy_from_slice(&KV3_V5_MAGIC);
        hdr[28..32].copy_from_slice(&(str_bytes_len as u32).to_le_bytes());
        hdr[32..36].copy_from_slice(&1u32.to_le_bytes()); // count_ints_b1
        hdr[40..44].copy_from_slice(&(types.len() as u32).to_le_bytes());
        hdr[72..76].copy_from_slice(&(b1.len() as u32).to_le_bytes());
        hdr[80..84].copy_from_slice(&(b2.len() as u32).to_le_bytes());
        hdr[88..92].copy_from_slice(&(b1_stream.len() as u32).to_le_bytes());
        hdr[96..100].copy_from_slice(&1u32.to_le_bytes()); // b4c = 1
        let mut aux_bomb = hdr;
        aux_bomb.extend_from_slice(&b1);
        aux_bomb.extend_from_slice(&b2);
        let err = Kv3Document::parse(&aux_bomb).unwrap_err().to_string();
        assert!(err.contains("node cap"), "expected MAX_KV3_NODES rejection, got: {err}");

        // 4. VRF-13: TY_ARRAY_TYPED_AUX reads TY_UINT16 from aux_b2 (header offset 64).
        let mut b1_s = Vec::new();
        // str_bytes_len = 0, count_shorts_b1 = 2 (values 0x1234, 0x5678), count_ints_b1 = 1 (0 strings)
        b1_s.extend_from_slice(&0x1234u16.to_le_bytes());
        b1_s.extend_from_slice(&0x5678u16.to_le_bytes());
        b1_s.extend_from_slice(&0u32.to_le_bytes()); // num_strings = 0
        let mut b2_s = Vec::new();
        b2_s.push(2u8); // aux array len = 2
        b2_s.push(0x19u8); // TY_ARRAY_TYPED_AUX
        b2_s.push(0x15u8); // TY_UINT16
        b2_s.extend_from_slice(&0xFF_EE_DD_00u32.to_le_bytes());
        let mut hdr_s = vec![0u8; KV3_V5_HEADER_SIZE];
        hdr_s[0..4].copy_from_slice(&KV3_V5_MAGIC);
        hdr_s[32..36].copy_from_slice(&1u32.to_le_bytes()); // count_ints_b1
        hdr_s[40..44].copy_from_slice(&2u32.to_le_bytes()); // types_len
        hdr_s[64..68].copy_from_slice(&2u32.to_le_bytes()); // count_shorts_b1 = 2
        hdr_s[72..76].copy_from_slice(&(b1_s.len() as u32).to_le_bytes());
        hdr_s[80..84].copy_from_slice(&(b2_s.len() as u32).to_le_bytes());
        hdr_s[88..92].copy_from_slice(&1u32.to_le_bytes()); // b1c = 1
        hdr_s.extend_from_slice(&b1_s);
        hdr_s.extend_from_slice(&b2_s);
        let parsed_s = Kv3Document::parse(&hdr_s).unwrap();
        assert_eq!(
            parsed_s.root.value,
            Kv3Value::Array(vec![
                Kv3Node { flag: 0, value: Kv3Value::UInt16(0x1234) },
                Kv3Node { flag: 0, value: Kv3Value::UInt16(0x5678) },
            ])
        );

        // 5. VRF-14: Kv3V5Block::rewrite_strings trims leading '/' & whitespace and rejects NUL.
        let kv_doc = Kv3Document {
            format_guid: [0u8; 16],
            comp_method: 0,
            root: Kv3Node::object(vec![("p".into(), Kv3Node::string(" /Models/Foo.vmat "))]),
        };
        let mut blk = Kv3V5Block::parse(&kv_doc.serialize(false).unwrap()).unwrap();
        let mut bad_map = HashMap::new();
        bad_map.insert("models/foo.vmat".into(), "bad\0val".into());
        assert!(blk.rewrite_strings(&bad_map).is_err());
        let mut good_map = HashMap::new();
        good_map.insert("models/foo.vmat".into(), "models/bar.vmat".into());
        assert_eq!(blk.rewrite_strings(&good_map).unwrap(), 1);
        assert!(blk.strings().unwrap().contains(&"models/bar.vmat".to_string()));
    }

    #[test]
    fn vrf_12_slice_codec_rejects_trailing_skippable_frame_and_large_window_log() {
        use crate::slice_codec::{decode_sync_bundle, encode_sync_zstd};

        let valid = encode_sync_zstd(b"glamour single frame payload 123456").unwrap();

        // 1. Append a valid Zstd skippable frame (magic 0x184D2A50, len=4, payload=DEAD) -> MUST REJECT!
        let mut with_skippable = valid.clone();
        with_skippable.extend_from_slice(&0x184D_2A50u32.to_le_bytes());
        with_skippable.extend_from_slice(&4u32.to_le_bytes());
        with_skippable.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        assert!(decode_sync_bundle(&with_skippable, 1024 * 1024).is_err());

        // 2. Concatenate a second Zstd frame -> MUST REJECT!
        let mut with_second = valid.clone();
        with_second.extend_from_slice(&valid[16..]);
        assert!(decode_sync_bundle(&with_second, 1024 * 1024).is_err());

        // 3. Zstd frame encoded with windowLog = 25 (32 MiB > 16 MiB cap) -> MUST REJECT!
        let mut big_win_out = Vec::new();
        big_win_out.extend_from_slice(b"SYNC");
        big_win_out.push(1);
        big_win_out.push(1);
        big_win_out.extend_from_slice(&0u16.to_le_bytes());
        let sample = vec![0x41u8; 64];
        big_win_out.extend_from_slice(&(sample.len() as u64).to_le_bytes());
        {
            let mut enc = zstd::stream::write::Encoder::new(&mut big_win_out, 3).unwrap();
            enc.window_log(25).unwrap();
            std::io::Write::write_all(&mut enc, &sample).unwrap();
            enc.finish().unwrap();
        }
        assert!(
            decode_sync_bundle(&big_win_out, 1024 * 1024).is_err(),
            "windowLog=25 frame must be rejected by MAX_SYNC_ZSTD_WINDOW_LOG=24"
        );
    }

    #[test]
    fn vrf_06_07_08_09_15_16_synthetic_remap_sound_switch_panorama_and_catalog() {
        use crate::hero_catalog::{HeroCatalog, is_shared_global_asset};
        use crate::kv3_ast::{Kv3Document, Kv3Node, Kv3Value};
        use crate::panorama_patch::{HOST_PANEL_NAME, HOST_SCRIPT_PATHS, patch_host_layout_scripts};
        use crate::sound_switch::HeroSoundSlotPlan;
        use crate::vpk::{VPK_INLINE_ARCHIVE, crc32};
        use crate::vrf::{RESOURCE_HEADER_VERSION, RerEntry, VrfBlock, serialize_rerl};

        fn mk_vrf(blocks: Vec<VrfBlock>, tail: Vec<u8>) -> Vec<u8> {
            VrfResource {
                header_version: RESOURCE_HEADER_VERSION,
                resource_version: 1,
                blocks,
                trailing_data: tail,
            }
            .serialize()
            .unwrap()
        }
        fn mk_kv3(root: Kv3Node) -> Vec<u8> {
            Kv3Document {
                format_guid: [0u8; 16],
                comp_method: 0,
                root,
            }
            .serialize(false)
            .unwrap()
        }
        fn mk_vpk(files: &[(&str, &[u8])]) -> VpkArchive {
            let mut inline = Vec::new();
            let mut specs = Vec::new();
            for &(p, b) in files {
                let off = inline.len() as u32;
                inline.extend_from_slice(b);
                specs.push(VpkDirSpec {
                    path: p.into(),
                    crc32: crc32(b),
                    archive_index: VPK_INLINE_ARCHIVE,
                    entry_offset: off,
                    entry_length: b.len() as u32,
                });
            }
            VpkArchive::from_bytes(build_vpk_v2_dir(&specs, &inline).unwrap()).unwrap()
        }

        // 1. VRF-06 & VRF-07: external `.vmesh_c` remapping + gen_idx >= 4 SFX modulo + root slot cap!
        let tex_bytes = vec![0x55u8; 128];
        let mat_bytes = mk_vrf(
            vec![VrfBlock {
                tag: *b"RERL",
                data: serialize_rerl(&[RerEntry {
                    resource_id: resource_id_hash("models/custom/tex.vtex"),
                    path: "models/custom/tex.vtex".into(),
                    flags: 0,
                }])
                .unwrap(),
            }],
            vec![],
        );
        let mesh_bytes = mk_vrf(
            vec![VrfBlock {
                tag: *b"RERL",
                data: serialize_rerl(&[RerEntry {
                    resource_id: resource_id_hash("models/custom/mat.vmat"),
                    path: "models/custom/mat.vmat".into(),
                    flags: 0,
                }])
                .unwrap(),
            }],
            vec![],
        );
        let mdl_bytes = mk_vrf(
            vec![VrfBlock {
                tag: *b"RERL",
                data: serialize_rerl(&[RerEntry {
                    resource_id: resource_id_hash("models/custom/ext.vmesh"),
                    path: "models/custom/ext.vmesh".into(),
                    flags: 0,
                }])
                .unwrap(),
            }],
            vec![],
        );
        let se_bytes = mk_vrf(
            vec![VrfBlock {
                tag: *b"DATA",
                data: mk_kv3(Kv3Node::object(vec![(
                    "hero.cast".into(),
                    Kv3Node::object(vec![(
                        "vsnd_files_track_01".into(),
                        Kv3Node {
                            flag: 1, // resource flag must be preserved!
                            value: Kv3Value::Array(vec![Kv3Node {
                                flag: 2,
                                value: Kv3Value::String("sounds/abilities/foo/cast.vsnd".into()),
                            }]),
                        },
                    )]),
                )])),
            }],
            vec![],
        );
        let snd_bytes = vec![0x11u8; 256];
        let stock = mk_vpk(&[
            ("models/heroes/foo/foo.vmdl_c", &mdl_bytes),
            ("soundevents/hero/foo.vsndevts_c", &se_bytes),
            ("sounds/abilities/foo/cast.vsnd_c", &snd_bytes),
        ]);
        let mod_vpk = mk_vpk(&[
            ("models/heroes/foo/foo.vmdl_c", &mdl_bytes),
            ("models/custom/ext.vmesh_c", &mesh_bytes),
            ("models/custom/mat.vmat_c", &mat_bytes),
            ("models/custom/tex.vtex_c", &tex_bytes),
            ("sounds/abilities/foo/cast.vsnd_c", &snd_bytes),
        ]);
        let hero_roots = HeroRootPaths {
            slug: "foo".into(),
            model_vmdl_c: Some("models/heroes/foo/foo.vmdl_c".into()),
            hero_soundevents_c: Some("soundevents/hero/foo.vsndevts_c".into()),
            vo_soundevents_c: None,
        };
        // Pass gen_idx = 5 -> visuals use 5 % 2 = r1, SFX uses 5 % 4 = r1 (NEVER r5!)
        let remapped = remap_hero_mod(&stock, &mod_vpk, &hero_roots, 5).unwrap();
        assert_eq!(remapped.meshes_slotted, 1);
        assert_eq!(remapped.materials_slotted, 1);
        assert_eq!(remapped.textures_slotted, 1);
        assert_eq!(remapped.sounds_slotted, 1);
        assert!(remapped.files.contains_key("models/glamour/foo/r1/mesh_00.vmesh_c"));
        assert!(remapped.files.contains_key("models/glamour/foo/r1/mat_00.vmat_c"));
        assert!(remapped.files.contains_key("models/glamour/foo/r1/tex_sm_00.vtex_c"));
        assert!(remapped.files.contains_key("sounds/glamour/foo/r1/sfx_sm_000.vsnd_c"));
        assert!(!remapped.files.keys().any(|k| k.contains("/r5/")));

        // 2. VRF-08 & VRF-15: HeroSoundSlotPlan preserves flags, rejects num_gens=0/5, wraps num_gens=2 across r0..r3,
        //    guards lazy materialize_generation, and reports skipped oversized mods.
        assert!(HeroSoundSlotPlan::build(&stock, "foo", "soundevents/hero/foo.vsndevts_c", 0).is_err());
        assert!(HeroSoundSlotPlan::build(&stock, "foo", "soundevents/hero/foo.vsndevts_c", 5).is_err());
        let lazy_plan =
            HeroSoundSlotPlan::build_lazy(&stock, "foo", "soundevents/hero/foo.vsndevts_c", 2).unwrap();
        assert!(lazy_plan.materialize_generation(0, None).is_err());
        let (mat_lazy, _) = lazy_plan
            .materialize_generation_with_stock(0, &stock, None)
            .unwrap();
        assert_eq!(mat_lazy.len(), 1);
        // Verify r0..r3 ALL exist and preserved flag=1 / elem flag=2!
        let plan_vrf = VrfResource::parse(&lazy_plan.compiled_soundevents).unwrap();
        let plan_doc = Kv3Document::parse(&plan_vrf.blocks[0].data).unwrap();
        let ev = plan_doc.root.get("hero.cast").unwrap();
        assert_eq!(ev.get("vsnd_files_track_01"), ev.get("vsnd_files_r0"));
        for g in 0..4u8 {
            let f = ev.get(&format!("vsnd_files_r{g}")).expect("all 4 r0..r3 must be populated");
            assert_eq!(f.flag, 1);
            let Kv3Value::Array(items) = &f.value else { panic!("expected array"); };
            assert_eq!(items[0].flag, 2);
            let expected_gen = g % 2;
            assert!(items[0].as_str().unwrap().contains(&format!("/r{expected_gen}/")));
        }

        // 3. VRF-09: panorama_patch handles 0 STYLES, 2 STYLES, and BinaryBlob inside LaCo!
        for styles_count in [0usize, 2usize] {
            let mut children = Vec::new();
            for _ in 0..styles_count {
                children.push(Kv3Node::object(vec![("eType".into(), Kv3Node::string("STYLES"))]));
            }
            children.push(Kv3Node::object(vec![
                ("eType".into(), Kv3Node::string("PANEL")),
                ("name".into(), Kv3Node::string(HOST_PANEL_NAME)),
                ("blob".into(), Kv3Node { flag: 0, value: Kv3Value::BinaryBlob(vec![9, 8, 7]) }),
            ]));
            let laco = mk_kv3(Kv3Node::object(vec![(
                "m_AST".into(),
                Kv3Node::object(vec![(
                    "m_pRoot".into(),
                    Kv3Node::object(vec![
                        ("eType".into(), Kv3Node::string("ROOT")),
                        ("vecChildren".into(), Kv3Node::array(children)),
                    ]),
                )]),
            )]));
            let raw_vxml = mk_vrf(
                vec![
                    VrfBlock { tag: *b"DATA", data: vec![0u8; 6] },
                    VrfBlock { tag: *b"LaCo", data: laco },
                ],
                vec![],
            );
            let patched = patch_host_layout_scripts(&raw_vxml).unwrap();
            let patched2 = patch_host_layout_scripts(&patched).unwrap();
            assert_eq!(patched, patched2);
            let pvrf = VrfResource::parse(&patched).unwrap();
            let pdoc = Kv3Document::parse(&pvrf.blocks[1].data).unwrap();
            let Kv3Value::Array(kids) = &pdoc.root.get("m_AST").unwrap().get("m_pRoot").unwrap().get("vecChildren").unwrap().value else {
                panic!("expected vecChildren");
            };
            let s_idx = kids.iter().position(|k| k.get("eType").and_then(Kv3Node::as_str) == Some("SCRIPTS")).unwrap();
            assert_eq!(s_idx, styles_count);
            let Kv3Value::Array(incs) = &kids[s_idx].get("vecChildren").unwrap().value else {
                panic!("expected SCRIPTS.vecChildren");
            };
            assert_eq!(incs.len(), HOST_SCRIPT_PATHS.len());
        }

        // 4. VRF-16: is_shared_global_asset trailing slash on models/props/ + models/heroes/ + strip_prefix("hero_")!
        assert!(is_shared_global_asset("models/props/barrel.vmdl_c"));
        assert!(!is_shared_global_asset("models/props_hero/hat.vmdl_c"));
        let vdata = mk_vrf(
            vec![VrfBlock {
                tag: *b"DATA",
                data: mk_kv3(Kv3Node::object(vec![(
                    "hero_hero_alpha".into(),
                    Kv3Node::object(vec![
                        ("m_HeroID".into(), Kv3Node { flag: 0, value: Kv3Value::Int32(99) }),
                        ("m_strModelName".into(), Kv3Node::string("models/heroes/hero_alpha/hero_alpha.vmdl")),
                    ]),
                )])),
            }],
            vec![],
        );
        let cat_vpk = mk_vpk(&[
            ("scripts/heroes.vdata_c", &vdata),
            ("models/heroes/hero_alpha/hero_alpha.vmdl_c", &mdl_bytes),
            ("soundevents/vo/generated_vo_hero_hero_alpha.vsndevts_c", &se_bytes),
        ]);
        let catalog = HeroCatalog::from_stock_vpk(&cat_vpk).unwrap();
        let h = catalog.get("hero_alpha").expect("strip_prefix('hero_') must preserve 'hero_alpha'");
        assert_eq!(
            h.roots.vo_soundevents_c.as_deref(),
            Some("soundevents/vo/generated_vo_hero_hero_alpha.vsndevts_c")
        );
        assert_eq!(
            catalog.owners_of("models/heroes/hero_alpha/custom.vtex_c"),
            vec!["hero_alpha".to_string()]
        );
    }

    #[test]
    fn real_deadlock_kv3_binary_blob_blocks_roundtrip_losslessly() {
        let Some(stock_path) = discover_stock_vpk_path() else {
            return;
        };
        use crate::kv3_ast::Kv3Document;

        let stock = VpkArchive::open(stock_path).unwrap();
        let targets: &[(&str, &[u8; 4])] = &[
            ("sounds/abilities/abrams/abrams_a1_siphonlife_cast.vsnd_c", b"CTRL"), // v5 LZ4 0-byte blob
            ("models/heroes_staging/archer/archer.vmdl_c", b"DSTF"),              // v5 LZ4 multi-chunk dependent-dict blobs
            ("models/heroes_staging/archer/archer.vmdl_c", b"PHYS"),              // v5 LZ4 small blobs
            ("models/heroes_staging/astro/astro_hat.vmdl_c", b"PHYS"),            // v4 LZ4 blobs
            ("models/heroes_staging/astro/materials/astro_v2_hat_fx_model.vmat_c", b"DATA"),
        ];
        for &(path, tag) in targets {
            let Ok(raw) = stock.read_entry(path) else {
                continue;
            };
            let vrf = VrfResource::parse(&raw).unwrap();
            let blk = vrf.blocks.iter().find(|b| &b.tag == tag).unwrap();
            let doc = Kv3Document::parse(&blk.data)
                .unwrap_or_else(|e| panic!("failed to parse {path} {:?}: {e}", std::str::from_utf8(tag)));
            for use_lz4 in [false, true] {
                let reser = doc.serialize(use_lz4).unwrap();
                let doc2 = Kv3Document::parse(&reser).unwrap();
                assert_eq!(
                    doc.root, doc2.root,
                    "BinaryBlob AST round-trip mismatch on {path} (use_lz4={use_lz4})"
                );
            }
        }
        // Also verify Zstd-compressed BinaryBlob block (`archer.vmdl_c ANIM`) preserves `comp_total` in Kv3V5Block!
        if let Ok(raw) = stock.read_entry("models/heroes_staging/archer/archer.vmdl_c") {
            let vrf = VrfResource::parse(&raw).unwrap();
            if let Some(anim) = vrf.blocks.iter().find(|b| &b.tag == b"ANIM") {
                let orig_ctot = u32::from_le_bytes(anim.data[52..56].try_into().unwrap());
                let kv = Kv3V5Block::parse(&anim.data).unwrap();
                let reser = kv.serialize().unwrap();
                let new_ctot = u32::from_le_bytes(reser[52..56].try_into().unwrap());
                let b1_c = u32::from_le_bytes(reser[76..80].try_into().unwrap());
                let b2_c = u32::from_le_bytes(reser[84..88].try_into().unwrap());
                assert!(
                    new_ctot > b1_c + b2_c && orig_ctot > 0,
                    "Kv3V5Block::serialize must include Zstd blob bytes in comp_total"
                );
            }
        }
    }

    #[test]
    fn align_vrf_file_size_256_and_vpk_external_preload_round_trip() {
        use crate::hash::resource_id_hash;
        use crate::vpk::{
            VPK_INLINE_ARCHIVE, VpkArchive, VpkDirSpec, build_vpk_v2_dir_with_external_preload,
            crc32,
        };
        use crate::vrf::{
            RESOURCE_HEADER_VERSION, RerEntry, VrfBlock, VrfResource, align_vrf_file_size_256,
            is_vrf_v12, serialize_rerl,
        };

        // 1. VRF resource with RERL + DATA + streaming trailing_data (e.g., .vtex_c / .vsnd_c).
        let trailing: Vec<u8> = (0u8..=255).cycle().take(1337).collect();
        let vrf = VrfResource {
            header_version: RESOURCE_HEADER_VERSION,
            resource_version: 1,
            blocks: vec![
                VrfBlock {
                    tag: *b"RERL",
                    data: serialize_rerl(&[RerEntry {
                        resource_id: resource_id_hash("models/glamour/nano/r0/mat_00.vmat"),
                        path: "models/glamour/nano/r0/mat_00.vmat".into(),
                        flags: 0,
                    }])
                    .unwrap(),
                },
                VrfBlock {
                    tag: *b"DATA",
                    data: vec![0xAB; 77],
                },
            ],
            trailing_data: trailing.clone(),
        };
        let raw = vrf.serialize().unwrap();
        assert!(is_vrf_v12(&raw));
        assert_ne!(raw[0], 0, "fixture should start unaligned so padding is exercised");

        let aligned = align_vrf_file_size_256(&raw).unwrap();
        assert_eq!(aligned[0], 0, "aligned VRF byte 0 must be 0x00");
        assert_eq!(
            align_vrf_file_size_256(&aligned).unwrap(),
            aligned,
            "alignment must be idempotent"
        );
        let parsed = VrfResource::parse(&aligned).unwrap();
        assert_eq!(parsed.blocks.len(), 2);
        assert_eq!(parsed.blocks[0].data, vrf.blocks[0].data);
        assert_eq!(parsed.blocks[1].data, vrf.blocks[1].data);
        assert_eq!(parsed.trailing_data, trailing);
        assert_eq!(
            parsed.rerl_entries().unwrap()[0].path,
            "models/glamour/nano/r0/mat_00.vmat"
        );

        // 2. VPK v2 external preload attaches [0x00] ONLY to external chunk entries (never 0x7FFF).
        let inline_payload = b"STATIC_INLINE_UI_XML".to_vec();
        let dir_bytes = build_vpk_v2_dir_with_external_preload(
            &[
                VpkDirSpec {
                    path: "panorama/layout/glamour_drawer.vxml_c".into(),
                    crc32: crc32(&inline_payload),
                    archive_index: VPK_INLINE_ARCHIVE,
                    entry_offset: 0,
                    entry_length: inline_payload.len() as u32,
                },
                VpkDirSpec {
                    path: "models/heroes/nano/nano.vmdl_c".into(),
                    crc32: 0,
                    archive_index: 1,
                    entry_offset: 0,
                    entry_length: (aligned.len() - 1) as u32,
                },
            ],
            &inline_payload,
            &[0x00],
        )
        .unwrap();

        let dir = VpkArchive::from_bytes(dir_bytes).unwrap();
        let ui_entry = dir.get("panorama/layout/glamour_drawer.vxml_c").unwrap();
        assert_eq!(ui_entry.archive_index, VPK_INLINE_ARCHIVE);
        assert_eq!(dir.read_entry("panorama/layout/glamour_drawer.vxml_c").unwrap(), inline_payload);

        let mdl_entry = dir.get("models/heroes/nano/nano.vmdl_c").unwrap();
        assert_eq!(mdl_entry.archive_index, 1);
        assert_eq!(mdl_entry.preload, vec![0x00]);
        assert_eq!(mdl_entry.entry_length as usize, aligned.len() - 1);

        // Reconstruct exactly as Source 2 CPackedStore::ReadData does: preload + chunk bytes.
        let mut reconstructed = mdl_entry.preload.clone();
        reconstructed.extend_from_slice(&aligned[1..]);
        assert_eq!(reconstructed, aligned);
        assert_eq!(VrfResource::parse(&reconstructed).unwrap().trailing_data, trailing);
    }

    #[test]
    fn round2_vrf_kv3_v4_shorts_and_vo_and_xl_texture_priorities() {
        use std::collections::BTreeMap;

        use crate::kv3_ast::{Kv3Document, Kv3Node, Kv3Value};
        use crate::remap::{HeroRootPaths, remap_hero_mod};
        use crate::vpk::{VPK_INLINE_ARCHIVE, VpkDirSpec, build_vpk_v2_dir, crc32};
        use crate::vrf::{RESOURCE_HEADER_VERSION, RerEntry, VrfBlock, VrfResource, serialize_rerl};

        // 1. KV3 v4 with count_shorts > 0 (type 17 = Int16, type 18 = UInt16) parses cleanly without shifting ints/types!
        let mut v4 = Vec::new();
        v4.extend_from_slice(&[0x04, b'3', b'V', b'K']); // KV3_V4_MAGIC
        v4.extend_from_slice(&[0u8; 16]); // format_guid
        let mut payload = Vec::new();
        // bytes2 (2-byte aligned, count_shorts = 2): -123i16, 4567u16
        payload.extend_from_slice(&(-123i16).to_le_bytes());
        payload.extend_from_slice(&4567u16.to_le_bytes());
        // bytes4 (4-byte aligned, count_ints = 4): [num_strings=2, obj_len=2, key0=0, key1=1]
        for w in [2i32, 2, 0, 1] {
            payload.extend_from_slice(&w.to_le_bytes());
        }
        // strings_and_types: "a\0b\0" + types [Object(0x09), Int16(0x14), UInt16(0x15)]
        let s_blob = b"a\0b\0";
        let ty_blob = &[0x09u8, 0x14, 0x15];
        payload.extend_from_slice(s_blob);
        payload.extend_from_slice(ty_blob);
        payload.extend_from_slice(&0xffeedd00u32.to_le_bytes());

        // 72-byte v4 header starts at offset 0 (4 magic + 16 guid + 52 fields)
        let mut hdr = [0u8; 52];
        let mut put_u32 = |off_from_0: usize, v: u32| {
            let rel = off_from_0 - 20;
            hdr[rel..rel + 4].copy_from_slice(&v.to_le_bytes());
        };
        put_u32(20, 0); // comp_method = uncompressed
        put_u32(28, 0); // count_bytes
        put_u32(32, 4); // count_ints
        put_u32(36, 0); // count_longs
        put_u32(40, (s_blob.len() + ty_blob.len()) as u32); // strings_and_types length
        put_u32(48, payload.len() as u32); // uncomp_len
        put_u32(52, payload.len() as u32); // comp_len
        put_u32(56, 0); // count_blobs
        put_u32(60, 0); // total_blob_bytes
        put_u32(64, 2); // count_shorts
        put_u32(68, 0); // sz_blob_blocks
        v4.extend_from_slice(&hdr);
        v4.extend_from_slice(&payload);

        let parsed_v4 = Kv3Document::parse(&v4).expect("KV3 v4 with count_shorts must parse");
        assert_eq!(parsed_v4.root.get("a").and_then(|n| match n.value { Kv3Value::Int16(v) => Some(v), _ => None }), Some(-123));
        assert_eq!(parsed_v4.root.get("b").and_then(|n| match n.value { Kv3Value::UInt16(v) => Some(v), _ => None }), Some(4567));

        // 2. VO 3-tier priority: a mandatory-large modded VO (>512 KiB) MUST get vo_lg_00 even when
        //    32 earlier cues have >512 KiB stock sizes and small modded overrides.
        let mk_vpk = |files: BTreeMap<String, Vec<u8>>| -> VpkArchive {
            let mut inline = Vec::new();
            let mut specs = Vec::new();
            for (path, bytes) in files {
                let off = inline.len() as u32;
                inline.extend_from_slice(&bytes);
                specs.push(VpkDirSpec {
                    path,
                    crc32: crc32(&bytes),
                    archive_index: VPK_INLINE_ARCHIVE,
                    entry_offset: off,
                    entry_length: bytes.len() as u32,
                });
            }
            VpkArchive::from_bytes(build_vpk_v2_dir(&specs, &inline).unwrap()).unwrap()
        };
        let mk_vrf = |blocks: Vec<VrfBlock>| -> Vec<u8> {
            VrfResource {
                header_version: RESOURCE_HEADER_VERSION,
                resource_version: 1,
                blocks,
                trailing_data: Vec::new(),
            }
            .serialize()
            .unwrap()
        };
        let mut stock_files = BTreeMap::new();
        let mut mod_files = BTreeMap::new();
        let mut se_entries = Vec::new();
        let large_bytes = vec![0x11u8; crate::remap::SLOT_VO_SM_SIZE as usize + 1];
        let small_bytes = vec![0x22u8; 16_384];
        for i in 0..33 {
            let p = format!("sounds/vo/nano/line_{i:02}.vsnd");
            se_entries.push((format!("vo_{i:02}"), Kv3Node::string(&p)));
            if i < 32 {
                stock_files.insert(format!("{p}_c"), large_bytes.clone());
                mod_files.insert(format!("{p}_c"), small_bytes.clone());
            } else {
                stock_files.insert(format!("{p}_c"), small_bytes.clone());
                mod_files.insert(format!("{p}_c"), large_bytes.clone());
            }
        }
        let vo_se_kv3 = Kv3Document {
            format_guid: [0u8; 16],
            comp_method: 0,
            root: Kv3Node::object(se_entries),
        }
        .serialize(false)
        .unwrap();
        let vo_se = mk_vrf(vec![VrfBlock {
            tag: *b"DATA",
            data: vo_se_kv3,
        }]);
        stock_files.insert("soundevents/vo/generated_vo_hero_nano.vsndevts_c".into(), vo_se);

        let stock_vpk = mk_vpk(stock_files);
        let mod_vpk = mk_vpk(mod_files);
        let vo_root = HeroRootPaths {
            slug: "nano".into(),
            model_vmdl_c: None,
            hero_soundevents_c: None,
            vo_soundevents_c: Some("soundevents/vo/generated_vo_hero_nano.vsndevts_c".into()),
        };
        let vo_remapped = remap_hero_mod(&stock_vpk, &mod_vpk, &vo_root, 0).unwrap();
        assert_eq!(
            vo_remapped
                .files
                .get("sounds/glamour/nano/r0/vo_lg_00.vsnd_c")
                .map(Vec::len),
            Some(large_bytes.len()),
            "mandatory-large modded VO line_32 (>512 KiB) must receive vo_lg_00 before 32 stock-only-large cues"
        );

        // 3. Deferred XL-first texture allocation: 37 small textures on mat_00 must NOT starve a 10 MiB
        //    texture on mat_01 out of tex_xl_00 (all 38 slots fit when largest textures allocate first).
        let mut tex_stock_files = BTreeMap::new();
        let mut tex_mod_files = BTreeMap::new();
        let mk_mat = |tex_paths: &[String]| -> Vec<u8> {
            let rerl = serialize_rerl(
                &tex_paths
                    .iter()
                    .map(|p| RerEntry {
                        resource_id: crate::hash::resource_id_hash(p),
                        path: p.clone(),
                        flags: 0,
                    })
                    .collect::<Vec<_>>(),
            )
            .unwrap();
            let data = Kv3Document {
                format_guid: [0u8; 16],
                comp_method: 0,
                root: Kv3Node::object(vec![(
                    "m_textureParams".into(),
                    Kv3Node::array(
                        tex_paths
                            .iter()
                            .map(|p| Kv3Node::object(vec![("m_pValue".into(), Kv3Node::string(p))]))
                            .collect(),
                    ),
                )]),
            }
            .serialize(false)
            .unwrap();
            mk_vrf(vec![
                VrfBlock { tag: *b"RERL", data: rerl },
                VrfBlock { tag: *b"DATA", data },
            ])
        };
        let vmdl_rerl = serialize_rerl(&[
            RerEntry {
                resource_id: crate::hash::resource_id_hash("materials/heroes/nano/m0.vmat"),
                path: "materials/heroes/nano/m0.vmat".into(),
                flags: 0,
            },
            RerEntry {
                resource_id: crate::hash::resource_id_hash("materials/heroes/nano/m1.vmat"),
                path: "materials/heroes/nano/m1.vmat".into(),
                flags: 0,
            },
        ])
        .unwrap();
        let vmdl_bytes = mk_vrf(vec![VrfBlock { tag: *b"RERL", data: vmdl_rerl }]);
        tex_stock_files.insert("models/heroes/nano/nano.vmdl_c".into(), vmdl_bytes.clone());
        tex_mod_files.insert("models/heroes/nano/nano.vmdl_c".into(), vmdl_bytes);
        let small_tex_paths: Vec<String> = (0..37)
            .map(|i| format!("materials/heroes/nano/small_{i:02}.vtex"))
            .collect();
        let m0 = mk_mat(&small_tex_paths);
        let m1 = mk_mat(&["materials/heroes/nano/huge4k.vtex".to_string()]);
        tex_stock_files.insert("materials/heroes/nano/m0.vmat_c".into(), m0.clone());
        tex_stock_files.insert("materials/heroes/nano/m1.vmat_c".into(), m1.clone());
        tex_mod_files.insert("materials/heroes/nano/m0.vmat_c".into(), m0);
        tex_mod_files.insert("materials/heroes/nano/m1.vmat_c".into(), m1);
        for p in &small_tex_paths {
            tex_mod_files.insert(format!("{p}_c"), vec![0x33u8; 8_000]);
        }
        tex_mod_files.insert("materials/heroes/nano/huge4k.vtex_c".into(), vec![0x55u8; 10 * 1024 * 1024]);
        let tex_stock_vpk = mk_vpk(tex_stock_files);
        let tex_mod_vpk = mk_vpk(tex_mod_files);
        let hero_root = HeroRootPaths {
            slug: "nano".into(),
            model_vmdl_c: Some("models/heroes/nano/nano.vmdl_c".into()),
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        let remapped = remap_hero_mod(&tex_stock_vpk, &tex_mod_vpk, &hero_root, 0).unwrap();
        assert_eq!(
            remapped.files.get("models/glamour/nano/r0/tex_xl_00.vtex_c").map(Vec::len),
            Some(10 * 1024 * 1024),
            "10 MiB texture on second material must be assigned tex_xl_00 ahead of 37 small textures"
        );
    }
}
