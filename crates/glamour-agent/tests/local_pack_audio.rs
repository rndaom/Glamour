//! Optional real full-pack regression. All writes are confined to a scratch profile.
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::Arc;

use glamour_agent::engine::GlamourEngine;
use glamour_agent::identity::DeviceIdentity;
use glamour_safety::audio_cdr::disarm_vsnd_bytes;
use glamour_vfs::layout::LOCAL_AUDIO;
use glamour_vrf::vpk::VpkArchive;
use glamour_vrf::vrf::VrfResource;
use glamour_vrf::{discover_stock_vpk_path, env_test_vpk_path};

fn link(source: &Path, dest: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(source.canonicalize().unwrap(), dest).unwrap();
    #[cfg(not(unix))]
    fs::copy(source, dest).unwrap();
}

fn verify_selection(engine: &GlamourEngine, selected: &VpkArchive, homer: Option<&VpkArchive>) {
    let mut checked = 0;
    let mut dedicated = 0;
    let mut decoded = HashSet::new();
    let mut misses = Vec::new();
    for path in selected.entries.keys().filter(|p| p.ends_with(".vsnd_c")) {
        let override_vpk = homer.filter(|vpk| vpk.contains(path));
        dedicated += usize::from(override_vpk.is_some());
        let source = override_vpk.unwrap_or(selected);
        let expected = source.read_entry(path).unwrap();
        let (idx, slot) = engine.bank.locate_slot(LOCAL_AUDIO, path).unwrap();
        assert_eq!(slot.preload_len, 0);
        let bytes = engine.bank.read_slot_exact_bytes(idx, path).unwrap();
        if *bytes != expected {
            misses.push(path);
        }
        checked += 1;
        let category = path.split('/').nth(1).unwrap();
        if decoded.insert(category) {
            let raw = engine
                .bank
                .read_chunk(idx, slot.offset, slot.length as usize);
            assert_eq!(raw.len(), slot.length as usize);
            assert!(raw[bytes.len()..].iter().all(|b| *b == 0));
            let pcm = |b: &[u8]| {
                let clean = disarm_vsnd_bytes(b, 32 * 1024 * 1024, 600.0).unwrap();
                VrfResource::parse(&clean).unwrap().trailing_data
            };
            assert!(
                pcm(&raw) == pcm(&expected),
                "wrong decoded audio for {path}"
            );
        }
    }
    eprintln!(
        "checked {checked} paths, {dedicated} dedicated, {} decoded categories, {} misses: {:?}",
        decoded.len(),
        misses.len(),
        &misses[..misses.len().min(5)]
    );
    assert_eq!(checked, 7385);
    assert!(misses.is_empty());
    assert_eq!(dedicated, if homer.is_some() { 52 } else { 0 });
    let mut rotated = 0;
    for (slug, plan) in engine.sound_plans.iter() {
        for (stem, path) in &plan.stem_to_stock_c {
            if !selected.contains(path) {
                continue;
            }
            let slot = format!("sounds/glamour/{slug}/r{}/{stem}_c", engine.sound_gen());
            let (idx, _) = engine.bank.locate_slot(slug, &slot).unwrap();
            let raw = engine.bank.read_slot_exact_bytes(idx, &slot).unwrap();
            let source = homer.filter(|vpk| vpk.contains(path)).unwrap_or(selected);
            assert!(
                *raw == source.read_entry(path).unwrap(),
                "wrong remap for {path}"
            );
            rotated += 1;
        }
    }
    eprintln!("verified {rotated} rotating hero slots");
    assert!(rotated > 3000);
    if let Some(homer) = homer {
        let voice = engine.sound_plans["gigawatt"].voice.as_ref().unwrap();
        let mut voice_count = 0;
        for (stem, path) in &voice.stem_to_stock_c {
            if !homer.contains(path) {
                continue;
            }
            // Read the path the game uses, including when the backing voice layer is r1.
            let slot = format!("sounds/glamour/gigawatt/r0/{stem}_c");
            let (idx, _) = engine.bank.locate_slot("gigawatt", &slot).unwrap();
            let raw = engine.bank.read_slot_exact_bytes(idx, &slot).unwrap();
            assert!(
                *raw == homer.read_entry(path).unwrap(),
                "wrong dedicated VO for {path}"
            );
            voice_count += 1;
        }
        eprintln!("verified {voice_count} dedicated voice slots");
        assert!(voice_count > 0);
    }
}

#[test]
fn full_sfx_packs_switch_original_paths_and_keep_dedicated_audio() {
    let (Some(stock), Some(ed), Some(johnny)) = (
        discover_stock_vpk_path(),
        env_test_vpk_path("GLAMOUR_TEST_SFX_VPK"),
        env_test_vpk_path("GLAMOUR_TEST_ALT_SFX_VPK"),
    ) else {
        return;
    };
    let root = std::env::temp_dir().join(format!("glamour-full-sfx-{}", std::process::id()));
    let addons = root.join("addons");
    let library = root.join("library");
    fs::create_dir_all(&addons).unwrap();
    fs::create_dir_all(&library).unwrap();
    let first = addons.join("pak01_dir.vpk");
    let second = addons.join("pak02_dir.vpk");
    link(&ed, &first);
    link(&johnny, &second);
    let stock = Arc::new(VpkArchive::open(stock).unwrap());
    let init = || {
        GlamourEngine::initialize(
            DeviceIdentity::load_or_create(&root.join("key")).unwrap(),
            stock.clone(),
            &addons,
            &library,
            root.join("settings.json"),
            root.join("cache"),
            BTreeMap::new(),
            false,
        )
        .unwrap()
    };
    let engine = init();
    let lib = engine.local_library_snapshot();
    let ed = &lib.archives[&first];
    let johnny = &lib.archives[&second];
    let pack_id = |path: &Path| {
        &lib.universal_packs
            .iter()
            .find(|p| p.source_vpk_path == path)
            .unwrap()
            .pack_id
    };
    let a = pack_id(&first);
    let b = pack_id(&second);
    let sounds = |vpk: &VpkArchive| {
        vpk.entries
            .keys()
            .filter(|p| p.ends_with(".vsnd_c"))
            .cloned()
            .collect::<HashSet<_>>()
    };
    let paths = sounds(ed);
    assert_eq!(paths, sounds(johnny));
    let globals: HashSet<_> = paths
        .iter()
        .filter(|p| engine.catalog.owners_of(p).is_empty())
        .collect();
    assert_eq!(globals.len(), 2915);
    for (id, archive) in [(b, johnny), (a, ed)] {
        let gen_before = engine.sound_gen();
        engine.select_global_pack(id, true, Some("audio")).unwrap();
        assert_eq!(engine.sound_gen(), (gen_before + 1) % 4);
        verify_selection(&engine, archive, None);
    }
    engine.select_global_pack(a, false, None).unwrap();
    for path in &paths {
        let (idx, _) = engine.bank.locate_slot(LOCAL_AUDIO, path).unwrap();
        assert!(
            *engine.bank.read_slot_exact_bytes(idx, path).unwrap()
                == stock.read_entry(path).unwrap(),
            "disabled pack leaked through {path}"
        );
    }
    drop(engine);
    let engine = init();
    let sample = *globals.iter().next().unwrap();
    let (idx, _) = engine.bank.locate_slot(LOCAL_AUDIO, sample).unwrap();
    assert!(
        *engine.bank.read_slot_exact_bytes(idx, sample).unwrap()
            == stock.read_entry(sample).unwrap()
    );
    fs::rename(&first, library.join("ed.vpk")).unwrap();
    fs::rename(&second, library.join("johnny.vpk")).unwrap();
    let homer = env_test_vpk_path("GLAMOUR_TEST_HOMER_VPK");
    if let Some(path) = &homer {
        link(path, &addons.join("pak03_dir.vpk"));
    }
    engine.rescan_local_library().unwrap();
    if homer.is_some() {
        let mods = engine.local_library_snapshot();
        let seven = mods.by_hero["gigawatt"]
            .iter()
            .find(|m| m.pack_hero_count == 1)
            .unwrap();
        engine
            .select_local_mod_slot("gigawatt", Some(seven.id.clone()), Some("audio"))
            .unwrap();
    }
    engine.select_global_pack(b, true, None).unwrap();
    engine.select_global_pack(a, false, None).unwrap();
    engine.rescan_local_library().unwrap();
    drop(engine);
    let engine = init();
    let homer = homer.map(|path| VpkArchive::open(path).unwrap());
    let mods = engine.local_library_snapshot();
    assert!(
        mods.universal_packs
            .iter()
            .all(|p| p.source_kind == "library")
    );
    verify_selection(
        &engine,
        &mods.archives[&library.join("johnny.vpk")],
        homer.as_ref(),
    );
    engine.select_global_pack(a, true, Some("audio")).unwrap();
    verify_selection(
        &engine,
        &mods.archives[&library.join("ed.vpk")],
        homer.as_ref(),
    );
    let m = mods
        .find_mod(
            "gigawatt",
            &mods.find_universal_pack(b).unwrap().hero_mods["gigawatt"],
        )
        .unwrap();
    let (slice, _) = mods.export_hero_slice_vpk(m).unwrap();
    let exported = VpkArchive::open_untrusted_inline_from_bytes(slice, 160 * 1024 * 1024).unwrap();
    assert!(exported.entries.keys().all(|path| !globals.contains(path)));
    drop(engine);
    fs::remove_dir_all(root).unwrap();
}
