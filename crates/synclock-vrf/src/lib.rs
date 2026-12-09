pub mod hash;
pub mod hero_catalog;
pub mod kv3;
pub mod kv3_ast;
pub mod panorama_patch;
pub mod remap;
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

        let tmp = std::env::temp_dir().join("synclock_vpk_test_dir.vpk");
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
            env_test_vpk_path("SYNCLOCK_TEST_SKIN_VPK"),
            env_test_vpk_path("SYNCLOCK_TEST_SFX_VPK"),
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

        // Verify rewritten nano.vmdl_c RERL points to models/synclock/nano/r0/mat_XX.vmat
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
                .any(|e| e.path.starts_with("models/synclock/nano/r0/mat_"))
        );
        for e in &new_rerl {
            assert_eq!(e.resource_id, resource_id_hash(&e.path));
        }

        // Verify rewritten materials point to models/synclock/nano/r0/tex_{sm,lg,xl}_XX.vtex!
        let mat0_bytes = cal_bundle
            .files
            .get("models/synclock/nano/r0/mat_00.vmat_c")
            .unwrap();
        let mat0 = VrfResource::parse(mat0_bytes).unwrap();
        let mat0_rerl = mat0.rerl_entries().unwrap();
        assert!(
            mat0_rerl
                .iter()
                .any(|e| e.path.starts_with("models/synclock/nano/r0/tex_"))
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
                .any(|s| s.starts_with("sounds/synclock/abrams/r1/sfx_"))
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
        assert!(seen.contains_key("sounds/synclock/abrams/r1/sfx_sm_000.vsnd_c"));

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
        let (Some(stock_path), Some(ed_path)) = (
            discover_stock_vpk_path(),
            env_test_vpk_path("SYNCLOCK_TEST_SFX_VPK"),
        ) else {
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
        } else {
            panic!("operators is not an array");
        }
        println!(
            "[DIAG] Patched {EIGHT_TRACK_SOUNDSTACK_PATH}: {} bytes",
            patched_8track.len()
        );

        // Build multi-gen Abrams soundevents (r0..r3) and materialize r0=EdEddnEddy, r1=Vanilla!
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
}
