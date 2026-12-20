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
use glamour_vrf::discover_stock_vpk_path;

fn require_fixtures() -> bool {
    std::env::var("GLAMOUR_REQUIRE_FIXTURES").as_deref() == Ok("1")
}

fn env_test_vpk_path(var: &str) -> Option<std::path::PathBuf> {
    let path = glamour_vrf::env_test_vpk_path(var);
    if path.is_none() {
        let optional = matches!(var, "GLAMOUR_TEST_SFX_VPK" | "GLAMOUR_TEST_ALT_SFX_VPK" | "GLAMOUR_TEST_HOMER_VPK");
        assert!(optional || !require_fixtures(), "missing {var}");
        eprintln!("Skipping missing {var}");
    }
    path
}

fn link(source: &Path, dest: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(source.canonicalize().unwrap(), dest).unwrap();
    #[cfg(not(unix))]
    fs::copy(source, dest).unwrap();
}

fn verify_selection(
    engine: &GlamourEngine,
    selected: &VpkArchive,
    homer: Option<&VpkArchive>,
    first: &mut BTreeMap<String, Vec<u8>>,
) {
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
            let original = first.entry(path.clone()).or_insert(expected);
            assert!(raw[original.len()..].iter().all(|b| *b == 0));
            let pcm = |b: &[u8]| {
                let clean = disarm_vsnd_bytes(b, 32 * 1024 * 1024, 600.0).unwrap();
                VrfResource::parse(&clean).unwrap().trailing_data
            };
            assert!(
                pcm(&raw) == pcm(original),
                "wrong decoded audio for {path}"
            );
        }
    }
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
    let mut first_reads = BTreeMap::new();
    let initial = engine.sound_gen();
    for (id, archive) in [(b, johnny), (a, ed)] {
        let gen_before = engine.sound_gen();
        engine.select_global_pack(id, true, Some("audio")).unwrap();
        assert_ne!(engine.sound_gen(), gen_before);
        assert_eq!(engine.sound_gen(), if id == a { initial } else { (initial + 1) % 4 });
        verify_selection(&engine, archive, None, &mut first_reads);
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
    first_reads.clear();
    verify_selection(
        &engine,
        &mods.archives[&library.join("johnny.vpk")],
        homer.as_ref(),
        &mut first_reads,
    );
    engine.select_global_pack(a, true, Some("audio")).unwrap();
    verify_selection(
        &engine,
        &mods.archives[&library.join("ed.vpk")],
        homer.as_ref(),
        &mut first_reads,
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

#[test]
fn late_peer_voice_keeps_read_stock_slot_across_matches() {
    let (Some(stock), Some(peer)) = (
        env_test_vpk_path("GLAMOUR_TEST_STOCK_VPK"),
        env_test_vpk_path("GLAMOUR_TEST_PEER_SLICE"),
    ) else {
        return;
    };
    let stock = VpkArchive::open(stock).unwrap();
    let peer = VpkArchive::open(peer).unwrap();
    let catalog = glamour_vrf::hero_catalog::HeroCatalog::from_stock_vpk(&stock).unwrap();
    let root = catalog.get("familiar").unwrap().roots.hero_soundevents_c.as_ref().unwrap();
    let plan = glamour_vrf::sound_switch::HeroSoundSlotPlan::build_lazy_for_catalog(
        &stock, &catalog, "familiar", root, 4,
    ).unwrap();
    let path = &plan.voice.as_ref().unwrap().stem_to_stock_c["vo_sm_1740.vsnd"];
    let slot = "sounds/glamour/familiar/r0/vo_sm_1740.vsnd_c";
    let files = plan.materialize_mod_overrides(0, &peer).unwrap().0;
    let stock_bytes = stock.read_entry(path).unwrap();
    let clip = files.get(slot).expect("peer slice must supply vo_sm_1740");
    assert!(clip != &stock_bytes, "peer clip must differ from stock");
    let clean = disarm_vsnd_bytes(clip, 512 * 1024 - 256, 120.0).unwrap();
    let bank = glamour_vfs::layout::VirtualVpkBank::build_with_options(
        Arc::new(stock), &[catalog.get("familiar").unwrap().roots.clone()], &BTreeMap::new(),
        &std::collections::HashMap::from([("familiar".into(), plan.lazy_vanilla_fallback_map(4))]),
        4, false,
    ).unwrap();
    bank.begin_match_visual_reads();
    let (idx, entry) = bank.locate_slot("familiar", slot).unwrap();
    let read = || bank.read_chunk(idx, entry.offset, entry.length as usize);
    let first = read();
    assert!(first.starts_with(&stock_bytes));
    bank.replace_hero_audio_layer("familiar", "late peer", 1,
        BTreeMap::from([(slot.replace("/r0/", "/r1/"), clean.clone())])).unwrap();
    bank.reset_audio_read_tracker();
    let second = read();
    assert!(second == first, "the first audio path changed after a late peer mount");
    let fresh = slot.replace("/r0/", "/r1/");
    let (index, new_slot) = bank.locate_slot("familiar", &fresh).unwrap();
    assert!(bank.read_chunk(index, new_slot.offset, clean.len()) == clean);
    bank.begin_match_visual_reads();
    assert_eq!(read(), first);
    assert!(bank.audio_restart_pending(1));

}

#[test]
fn pack_stream_survey() {
    for var in ["GLAMOUR_TEST_SOUND_PACK", "GLAMOUR_TEST_SOUND_PACK_B"] {
        let Some(path) = env_test_vpk_path(var) else { continue };
        let pack = VpkArchive::open(path).unwrap();
        let mut issues = BTreeMap::new();
        let mut count = 0;
        for path in pack.entries.keys().filter(|p| p.ends_with(".vsnd_c")) {
            count += 1;
            if let Err(error) = glamour_safety::audio_cdr::check_vsnd_stream(&pack.read_entry(path).unwrap()) {
                *issues.entry(error).or_insert(0usize) += 1;
            }
        }
        assert!(count > 0 || !require_fixtures(), "no clips checked in {var}");
        assert!(issues.is_empty(), "{var}: {issues:?}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn repeated_pack_and_peer_audio_reads() {
    use glamour_agent::config::{GlamourSettings, HeroModDescriptor, PeerStateWire};
    use glamour_agent::identity::sha256_hex;
    use glamour_safety::audio_cdr::check_vsnd_stream;
    use std::time::{Duration, Instant};

    let (Some(stock_path), Some(pack_a), Some(pack_b), Some(peer_path)) = (
        env_test_vpk_path("GLAMOUR_TEST_STOCK_VPK"),
        env_test_vpk_path("GLAMOUR_TEST_SOUND_PACK"),
        env_test_vpk_path("GLAMOUR_TEST_SOUND_PACK_B"),
        env_test_vpk_path("GLAMOUR_TEST_PEER_SLICE"),
    ) else {
        return;
    };
    let stock = Arc::new(VpkArchive::open(stock_path).unwrap());
    let peer = fs::read(peer_path).unwrap();
    let sha = sha256_hex(&peer);
    let publisher = DeviceIdentity::generate().device_id;
    let desc = HeroModDescriptor {
        hero_slug: "familiar".into(), slice_sha256: sha.clone(),
        source: "r2".into(), download_url: Some(format!("/v1/slices/{sha}")),
        display_name: "Rem".into(), byte_size: peer.len() as u64,
        has_visuals: true, has_audio: true, verified_sfw: true, nsfw: false,
        gb_mod_id: None, gb_file_id: None, audio_layer: None, report_count: None,
    };
    let room = [PeerStateWire {
        device_id: publisher.clone(), confirmed_hero: Some("familiar".into()),
        roster_heroes: vec!["familiar".into()], mods: BTreeMap::from([("familiar".into(), desc)]),
    }];
    let resources = || {
        let status = fs::read_to_string("/proc/self/status").unwrap();
        let kb = status.lines().find_map(|s| s.strip_prefix("VmRSS:"))
            .unwrap().split_whitespace().next().unwrap().parse::<usize>().unwrap();
        (kb / 1024, fs::read_dir("/proc/self/fd").unwrap().count())
    };
    for mode in ["library", "addons"] {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-fixtures")
            .join(DeviceIdentity::generate().device_id);
        for dir in ["library", "addons"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let a = root.join(mode).join("pak01_dir.vpk");
        let b = root.join(mode).join("pak02_dir.vpk");
        link(&pack_a, &a);
        link(&pack_b, &b);
        GlamourSettings {
            trusted_peers: [publisher.clone()].into_iter().collect(),
            ..Default::default()
        }.save(&root.join("settings.json")).unwrap();
        let engine = GlamourEngine::initialize(
            DeviceIdentity::generate(), stock.clone(), &root.join("addons"), &root.join("library"),
            root.join("settings.json"), root.join("cache"), BTreeMap::new(), false,
        ).unwrap();
        let lib = engine.local_library_snapshot();
        let ids = [&a, &b].map(|path| lib.universal_packs.iter()
            .find(|p| &p.source_vpk_path == path).unwrap().pack_id.clone());
        let directory = VpkArchive::from_bytes(engine.bank.dir_vpk_bytes.as_ref().clone()).unwrap();
        let mut refs = HashSet::new();
        for path in directory.entries.keys().filter(|p| p.ends_with(".vsndevts_c")) {
            let entry = &directory.entries[path];
            let raw = if entry.archive_index == glamour_vrf::vpk::VPK_INLINE_ARCHIVE {
                directory.read_entry(path).unwrap()
            } else {
                let idx = entry.archive_index as usize - 1;
                let Some(data) = engine.bank.read_slot_exact_bytes(idx, path) else { continue };
                data.as_ref().clone()
            };
            for s in VrfResource::parse(&raw).unwrap().kv3_strings_in(b"DATA").unwrap() {
                let norm = glamour_vrf::vpk::normalize_path(&s);
                let logical = norm.strip_suffix("_c").unwrap_or(&norm);
                if logical.ends_with(".vsnd") {
                    let clip = format!("{logical}_c");
                    assert!(directory.contains(&clip) || stock.contains(&clip), "dangling {path} -> {clip}");
                    refs.insert(clip);
                }
            }
        }
        assert!(!refs.is_empty());
        drop(directory);
        let mut baseline = None;
        let mut peak = Duration::ZERO;

        let mut ledger = BTreeMap::new();
        let reserved = lib.archives[&a].entries.keys().find(|p| p.ends_with(".vsnd_c")).unwrap();
        for cycle in 0..12 {
            let choice = cycle % 2;
            engine.select_global_pack(&ids[choice], true, Some("audio")).unwrap();
            let selected = &lib.archives[if choice == 0 { &a } else { &b }];
            engine.on_match_found(format!("audio-{cycle}"));
            let mut seen = BTreeMap::new();
            let mut check = |slug: &str, path: &str, expected: &[u8]| {
                let (idx, slot) = engine.bank.locate_slot(slug, path).unwrap();
                let (len, digest) = ledger.entry((idx, slot.offset)).or_insert_with(|| (expected.len(), sha256_hex(expected)));
                let raw = engine.bank.read_chunk(idx, slot.offset, *len);
                assert!(sha256_hex(&raw) == *digest, "unexpected {mode} cycle {cycle} clip {path}");
                check_vsnd_stream(&raw).unwrap_or_else(|e| panic!("{path}: {e}"));
                seen.insert((idx, slot.offset), (raw.len(), digest.clone()));
            };
            for path in selected.entries.keys().filter(|p| p.ends_with(".vsnd_c")) {
                if cycle != 0 || path != reserved {
                    check(LOCAL_AUDIO, path, &selected.read_entry(path).unwrap());
                }
            }
            for slug in engine.sound_plans.keys() {
                if let Some(active) = engine.bank.active_hero_state(slug) {
                    for (path, data) in &active.files {
                        if path.ends_with(".vsnd_c") {
                            check(slug, path, data);
                        }
                    }
                }
            }
            let request = engine.process_room_state(&room, Instant::now() + Duration::from_secs(5));
            assert!(!request.is_empty());
            let (idx, slot) = engine.bank.locate_slot("familiar", "sounds/glamour/familiar/r0/vo_sm_1740.vsnd_c").unwrap();
            let probe = engine.bank.read_chunk(idx, slot.offset, 4096);
            std::thread::scope(|scope| {
                let task = scope.spawn(|| engine.apply_downloaded_peer_mod("familiar", &sha, &peer).unwrap());
                while !task.is_finished() {
                    let start = Instant::now();
                    let read = engine.bank.try_read_chunk_nonblocking(idx, slot.offset, 4096).unwrap();
                    peak = peak.max(start.elapsed());
                    assert!(read == probe);
                    std::thread::sleep(Duration::from_millis(1));
                }
                assert!(task.join().unwrap());
            });
            let active = engine.bank.active_hero_state("familiar").unwrap();
            let mut voices = 0;
            for (path, data) in &active.files {
                if path.ends_with(".vsnd_c") {
                    check_vsnd_stream(data).unwrap_or_else(|e| panic!("{path}: {e}"));
                    voices += 1;
                }
            }
            assert!(voices > 1000);
            drop(active);
            engine.process_room_state(&[], Instant::now() + Duration::from_secs(2));
            engine.select_global_pack(&ids[1-choice], true, Some("audio")).unwrap();
            assert!(engine.snapshot().audio_restart_pending);
            if cycle == 0 {
                check(LOCAL_AUDIO, reserved, &lib.archives[&b].read_entry(reserved).unwrap());
            }
            assert!(!seen.is_empty() || !require_fixtures(), "no {mode} clips checked in cycle {cycle}");
            for ((idx, offset), (len, digest)) in seen {
                assert_eq!(sha256_hex(&engine.bank.read_chunk(idx, offset, len)), digest, "changed {idx} at {offset}");
            }
            engine.on_match_ended();
            let (rss, handles) = resources();
            if cycle == 3 {
                baseline = Some((rss, handles));
            }
            if let Some((mb, count)) = baseline {
                assert!(handles <= count + 6 && rss <= mb + 512, "growth from {mb} MiB and {count} handles to {rss} MiB and {handles} handles");
            }
            assert!(peak < Duration::from_millis(500), "nonblocking read took {peak:?}");
        }
        drop(engine);
        fs::remove_dir_all(root).unwrap();
    }
}
