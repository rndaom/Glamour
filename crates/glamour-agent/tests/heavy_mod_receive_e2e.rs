//! Receiver-side end-to-end stress test on real heavy 4K skin & large/long audio Deadlock mods.
//!
//! Covers the full wire + receiver pipeline without hardcoding machine paths:
//! 1. Discovers Deadlock's `game/citadel/addons` via `glamour_vrf::discover_deadlock_citadel_dir()`
//!    (plus optional `GLAMOUR_TEST_SKIN_VPK` / `GLAMOUR_TEST_SFX_VPK`), returning cleanly on CI
//!    hosts without proprietary Steam VPKs.
//! 2. Scans real addon VPKs via `LocalModLibrary::scan_with_cache`.
//! 3. For every safe playable hero mod (covering all heavy `> 30 MiB` 4K skins, `> 50`-sound
//!    audio/VO packs, and long ult/death audio mods):
//!    - Exports the isolated hero slice via `export_hero_slice_vpk` (`<= 160 MiB`).
//!    - Round-trips through deterministic `SYNC` v1 zstd (`encode_sync_zstd` -> `decode_sync_bundle`).
//!    - Applies on an in-match receiver `GlamourEngine` (`on_match_found` -> `process_room_state`
//!      -> `apply_downloaded_peer_mod`), exercising `validate_hero_files`, Audio CDR
//!      (`disarm_vsnd_bytes`), `remap_hero_mod`, and `VirtualVpkBank::set_hero_state`.
//!    - Verifies `"Loaded"` status, non-empty `active_hero_files`, zero silent SFX/VO drops for
//!      hero soundevent cues, exact `read_chunk` readback, and signed 2 GiB (`i32::MAX`) chunk
//!      safety across every hero chunk.
//! 4. Also tests combined Skin + Audio dual-mod hero slices (`export_combined_hero_slice_vpk`)
//!    through the identical zstd + `apply_downloaded_peer_mod` receiver path.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use glamour_agent::config::{HeroModDescriptor, PeerStateWire, GlamourSettings};
use glamour_agent::engine::GlamourEngine;
use glamour_agent::identity::{DeviceIdentity, sha256_hex};
use glamour_agent::library::{LocalHeroMod, LocalModLibrary};
use glamour_vrf::kv3_ast::{Kv3Document, Kv3Node};
use glamour_vrf::slice_codec::{
    decode_sync_bundle, encode_sync_zstd, inspect_sync_header, is_sync_bundle,
};
use glamour_vrf::vpk::{MAX_UNTRUSTED_VPK_BYTES, VpkArchive, normalize_path};
use glamour_vrf::vrf::VrfResource;
use glamour_vrf::{discover_deadlock_citadel_dir, env_test_vpk_path};

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Default)]
struct MountedStats {
    zstd_bytes: usize,
    total_active: usize,
    visual_files: usize,
    audio_files: usize,
    sfx_pcm16: usize,
    sfx_mp3: usize,
    vo_files: usize,
}

fn mib(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn vpk_file_label(path: &Path) -> String {
    path.file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("<unknown>")
        .to_string()
}

fn vsnd_format_name(bytes: &[u8]) -> Option<String> {
    let vrf = VrfResource::parse(bytes).ok()?;
    let ctrl = vrf.blocks.iter().find(|b| &b.tag == b"CTRL")?;
    let doc = Kv3Document::parse(&ctrl.data).ok()?;
    doc.root
        .get("m_vSound")
        .and_then(|v| v.get("m_nFormat"))
        .and_then(Kv3Node::as_str)
        .map(str::to_string)
}

fn verify_chunk_readback(
    receiver: &GlamourEngine,
    hero_slug: &str,
    active_files: &BTreeMap<String, Vec<u8>>,
    expect_visuals: bool,
    expect_audio: bool,
) -> (usize, usize, usize, usize, usize) {
    let mut visual_count = 0usize;
    let mut audio_count = 0usize;
    let mut sfx_pcm16 = 0usize;
    let mut sfx_mp3 = 0usize;
    let mut vo_count = 0usize;
    let mut sample_visual: Option<(&String, &Vec<u8>)> = None;
    let mut sample_sfx: Option<(&String, &Vec<u8>)> = None;
    let mut sample_vo: Option<(&String, &Vec<u8>)> = None;

    for (path, bytes) in active_files {
        assert!(
            !bytes.is_empty(),
            "active mounted file '{path}' for '{hero_slug}' is empty"
        );
        if path.ends_with(".vmdl_c") || path.ends_with(".vmat_c") || path.ends_with(".vtex_c") {
            visual_count += 1;
            if sample_visual.is_none() || path.ends_with(".vmdl_c") {
                sample_visual = Some((path, bytes));
            }
        } else if path.ends_with(".vsnd_c") || path.ends_with(".vsndevts_c") {
            audio_count += 1;
            if path.ends_with(".vsnd_c") {
                // Every mounted audio file on the receiver must remain a valid parseable VRF resource.
                VrfResource::parse(bytes).unwrap_or_else(|e| {
                    panic!("mounted audio '{path}' for '{hero_slug}' failed VRF parse: {e}")
                });
                if path.contains("/sfx_") {
                    match vsnd_format_name(bytes).as_deref() {
                        Some("PCM16") => sfx_pcm16 += 1,
                        Some("MP3") => sfx_mp3 += 1,
                        other => panic!(
                            "unexpected CDR audio format {other:?} on mounted SFX '{path}' for '{hero_slug}'"
                        ),
                    }
                    if sample_sfx.is_none() {
                        sample_sfx = Some((path, bytes));
                    }
                } else if path.contains("/vo_") {
                    vo_count += 1;
                    if sample_vo.is_none() {
                        sample_vo = Some((path, bytes));
                    }
                }
            }
        }
    }

    if expect_visuals {
        assert!(
            visual_count > 0,
            "expected mounted visual files for '{hero_slug}', got 0 (active_files={})",
            active_files.len()
        );
    }
    if expect_audio {
        assert!(
            audio_count > 0,
            "expected mounted audio files for '{hero_slug}', got 0 (active_files={})",
            active_files.len()
        );
    }

    // Verify chunk readback on representative mounted slots (visual + SFX + VO where present).
    let mut targets: Vec<(&String, &Vec<u8>)> = Vec::new();
    if let Some(v) = sample_visual {
        targets.push(v);
    }
    if let Some(a) = sample_sfx {
        targets.push(a);
    }
    if let Some(vo) = sample_vo {
        targets.push(vo);
    }
    if targets.is_empty()
        && let Some(first) = active_files.iter().next()
    {
        targets.push(first);
    }

    for (slot_path, expected_bytes) in targets {
        let (chunk_idx, slot) = receiver.bank.locate_slot(hero_slug, slot_path)
            .unwrap_or_else(|| {
                panic!("active file '{slot_path}' not found in chunk layout for '{hero_slug}'")
            });
        assert!(
            expected_bytes.len() <= slot.logical_capacity(),
            "active file '{slot_path}' ({} B) exceeds slot length ({} B)",
            expected_bytes.len(),
            slot.logical_capacity()
        );
        let probe_len = expected_bytes.len().min(64 * 1024);
        let read_back = receiver.bank.read_logical_slot(chunk_idx, slot, probe_len);
        assert_eq!(
            read_back.len(),
            probe_len,
            "short read_chunk for '{hero_slug}' slot '{slot_path}'"
        );
        assert_eq!(
            &read_back[..],
            &expected_bytes[..probe_len],
            "read_chunk bytes mismatch for '{hero_slug}' slot '{slot_path}'"
        );
    }

    (visual_count, audio_count, sfx_pcm16, sfx_mp3, vo_count)
}

fn verify_zero_dropped_audio_cues(
    receiver: &GlamourEngine,
    hero_slug: &str,
    slice_vpk_bytes: &[u8],
    active_gen: u8,
    active_files: &BTreeMap<String, Vec<u8>>,
    label: &str,
) {
    let tmp_slice = std::env::temp_dir().join(format!(
        "glamour_verify_slice_{}_{}.vpk",
        std::process::id(),
        hero_slug
    ));
    std::fs::write(&tmp_slice, slice_vpk_bytes).unwrap();
    let slice_vpk =
        VpkArchive::open_untrusted_inline(&tmp_slice, MAX_UNTRUSTED_VPK_BYTES).unwrap();

    if let Some(plan) = receiver.sound_plans.get(hero_slug) {
        for (stock_logical, stem) in &plan.stock_to_slot_stem {
            let stock_c = format!("{stock_logical}_c");
            if !slice_vpk.contains(&stock_c) {
                continue;
            }
            let slot_p = format!("sounds/glamour/{hero_slug}/r{active_gen}/{stem}_c");
            assert!(
                active_files.contains_key(&slot_p),
                "hero SFX cue '{stock_c}' in {label} was silently dropped (assigned stem '{stem}', mod={} B)",
                slice_vpk.read_entry(&stock_c).map(|b| b.len()).unwrap_or(0)
            );
        }
    }

    if let Some(vo_se) = receiver
        .catalog
        .get(hero_slug)
        .and_then(|h| h.roots.vo_soundevents_c.as_deref())
        && let Ok(se_raw) = slice_vpk
            .read_entry(vo_se)
            .or_else(|_| receiver.stock.read_entry(vo_se))
        && let Ok(se_vrf) = VrfResource::parse(&se_raw)
        && let Ok(strings) = se_vrf.kv3_strings_in(b"DATA")
    {
        let mut expected_vo = BTreeSet::new();
        for s in strings {
            let norm = normalize_path(&s);
            if norm.ends_with(".vsnd") {
                let compiled = format!("{norm}_c");
                if slice_vpk.contains(&compiled) {
                    expected_vo.insert(compiled);
                }
            }
        }
        let mounted_vo = active_files.keys().filter(|k| k.contains("/vo_")).count();
        assert_eq!(
            mounted_vo,
            expected_vo.len(),
            "VO cue count mismatch for '{hero_slug}' in {label}: mounted {mounted_vo} vs {} referenced in {vo_se}",
            expected_vo.len()
        );
    }

    let _ = std::fs::remove_file(&tmp_slice);
}

#[allow(clippy::too_many_arguments)]
fn run_receiver_roundtrip(
    receiver: &GlamourEngine,
    sender_peer_id: &str,
    hero_slug: &str,
    display_name: &str,
    has_visuals: bool,
    has_audio: bool,
    vpk_bytes: &[u8],
    expected_vpk_sha: &str,
) -> MountedStats {
    assert!(
        !vpk_bytes.is_empty(),
        "exported slice for '{hero_slug}' ({display_name}) is empty"
    );
    assert!(
        vpk_bytes.len() <= MAX_UNTRUSTED_VPK_BYTES,
        "exported slice for '{hero_slug}' ({display_name}) is {:.2} MiB, exceeding {} MiB cap",
        mib(vpk_bytes.len()),
        MAX_UNTRUSTED_VPK_BYTES / (1024 * 1024)
    );

    // 1. Deterministic SYNC v1 zstd wire round-trip.
    let bundle = encode_sync_zstd(vpk_bytes).unwrap_or_else(|e| {
        panic!("encode_sync_zstd failed for '{hero_slug}' ({display_name}): {e}")
    });
    assert!(
        is_sync_bundle(&bundle),
        "encoded bundle for '{hero_slug}' missing SYNC magic"
    );
    let hdr = inspect_sync_header(&bundle).unwrap_or_else(|e| {
        panic!("inspect_sync_header failed for '{hero_slug}' ({display_name}): {e}")
    });
    assert_eq!(hdr.uncompressed_len, vpk_bytes.len() as u64);

    let decoded_vpk = decode_sync_bundle(&bundle, MAX_UNTRUSTED_VPK_BYTES).unwrap_or_else(|e| {
        panic!("decode_sync_bundle failed for '{hero_slug}' ({display_name}): {e}")
    });
    assert_eq!(
        decoded_vpk.len(),
        vpk_bytes.len(),
        "decoded length mismatch for '{hero_slug}' ({display_name})"
    );
    assert_eq!(
        decoded_vpk, vpk_bytes,
        "decoded bytes differ from exported slice for '{hero_slug}' ({display_name})"
    );
    let decoded_sha = sha256_hex(&decoded_vpk);
    assert_eq!(
        decoded_sha, expected_vpk_sha,
        "SHA-256 mismatch after SYNC zstd round-trip for '{hero_slug}' ({display_name})"
    );

    // 2. Register trusted peer in receiver's active match room (fresh map load per slice case).
    receiver.bank.reset_visual_read_tracker();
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
    let to_fetch =
        receiver.process_room_state(&[peer_wire], Instant::now() + Duration::from_secs(30));
    assert!(
        to_fetch.iter().any(|(s, _, _)| s == hero_slug),
        "process_room_state did not schedule trusted peer fetch for '{hero_slug}' ({display_name})"
    );

    // 3. Apply downloaded slice through the real receiver path (validation + Audio CDR + remap + VFS).
    let applied = receiver
        .apply_downloaded_peer_mod(hero_slug, &decoded_sha, &decoded_vpk)
        .unwrap_or_else(|e| {
            panic!("apply_downloaded_peer_mod errored for '{hero_slug}' ({display_name}): {e}")
        });

    let snap = receiver.snapshot();
    let peer_status = snap
        .match_state
        .peers
        .iter()
        .find(|p| p.hero_slug == hero_slug)
        .map(|p| p.status.clone())
        .unwrap_or_else(|| "<missing>".into());

    assert!(
        applied,
        "apply_downloaded_peer_mod returned Ok(false) for '{hero_slug}' ({display_name}); peer status = '{peer_status}'"
    );
    assert_eq!(
        peer_status, "Loaded",
        "expected status 'Loaded' for '{hero_slug}' ({display_name}), got '{peer_status}'"
    );

    // 4. Verify VirtualVpkBank active state + read_chunk readback + zero dropped audio cues.
    let (active_gen, active_files) = receiver
        .bank
        .active_hero_files(hero_slug)
        .unwrap_or_else(|| {
            panic!(
                "receiver.bank.active_hero_files('{hero_slug}') is None after apply ({display_name})"
            )
        });
    assert!(
        !active_files.is_empty(),
        "receiver.bank has 0 active files for '{hero_slug}' ({display_name})"
    );

    let (visual_files, audio_files, sfx_pcm16, sfx_mp3, vo_files) =
        verify_chunk_readback(receiver, hero_slug, &active_files, has_visuals, has_audio);

    if has_audio {
        verify_zero_dropped_audio_cues(
            receiver,
            hero_slug,
            &decoded_vpk,
            active_gen,
            &active_files,
            display_name,
        );
    }

    for chunk in &receiver.bank.chunks {
        assert!(
            chunk.total_size <= i32::MAX as u64,
            "virtual VPK chunk '{}' ({} bytes) exceeded signed 2 GiB limit",
            chunk.file_name,
            chunk.total_size
        );
    }

    MountedStats {
        zstd_bytes: bundle.len(),
        total_active: active_files.len(),
        visual_files,
        audio_files,
        sfx_pcm16,
        sfx_mp3,
        vo_files,
    }
}

#[test]
fn real_heavy_and_audio_mods_receive_e2e_stress() {
    let Some(citadel_dir) = discover_deadlock_citadel_dir() else {
        eprintln!("[heavy_mod_receive_e2e] Deadlock citadel dir not found; skipping.");
        return;
    };
    let stock_path = citadel_dir.join("pak01_dir.vpk");
    let addons_dir = citadel_dir.join("addons");
    if !stock_path.is_file() || !addons_dir.is_dir() {
        eprintln!("[heavy_mod_receive_e2e] stock VPK or addons/ missing; skipping.");
        return;
    }

    let base = std::env::temp_dir().join(format!(
        "glamour_heavy_receive_e2e_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let _cleanup = TempDirGuard(base.clone());

    let rx_addons = base.join("rx_addons");
    let rx_library = base.join("rx_library");
    let rx_cache = base.join("rx_cache");
    let scan_extra_lib = base.join("scan_extra_lib");
    let scan_cache = base.join("scan_cache");
    for d in [
        &rx_addons,
        &rx_library,
        &rx_cache,
        &scan_extra_lib,
        &scan_cache,
    ] {
        std::fs::create_dir_all(d).unwrap();
    }

    // Opportunistically include optional env test VPKs in the scan library if set and distinct.
    let mut existing_addon_canon: BTreeSet<PathBuf> = BTreeSet::new();
    if let Ok(rd) = std::fs::read_dir(&addons_dir) {
        for entry in rd.flatten() {
            if let Ok(c) = std::fs::canonicalize(entry.path()) {
                existing_addon_canon.insert(c);
            }
        }
    }
    for env_var in ["GLAMOUR_TEST_SKIN_VPK", "GLAMOUR_TEST_SFX_VPK"] {
        if let Some(p) = env_test_vpk_path(env_var) {
            let canon = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
            if !existing_addon_canon.contains(&canon) {
                let dst = scan_extra_lib.join(
                    p.file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("extra.vpk"),
                );
                #[cfg(unix)]
                let linked = std::os::unix::fs::symlink(&p, &dst).is_ok();
                #[cfg(not(unix))]
                let linked = false;
                if !linked {
                    let _ = std::fs::copy(&p, &dst);
                }
            }
        }
    }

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

    // Baseline check 1: every virtual VPK chunk stays safely below signed 2 GiB (i32::MAX).
    let max_chunk_size = receiver
        .bank
        .chunks
        .iter()
        .map(|c| c.total_size)
        .max()
        .unwrap_or(0);
    for chunk in &receiver.bank.chunks {
        assert!(
            chunk.total_size <= i32::MAX as u64,
            "chunk '{}' ({} bytes) exceeded signed 2 GiB limit",
            chunk.file_name,
            chunk.total_size
        );
    }

    // Baseline check 2: every looping (`_lp`) hero SFX cue across all heroes receives an 8 MiB `sfx_lg` slot.
    for (slug, plan) in receiver.sound_plans.iter() {
        for (logical, stem) in &plan.stock_to_slot_stem {
            if logical.contains("_lp") {
                assert!(
                    stem.starts_with("sfx_lg_"),
                    "hero '{slug}' loop cue '{logical}' was placed in small slot '{stem}' instead of sfx_lg"
                );
            }
        }
    }
    println!(
        "[heavy_mod_receive_e2e] Receiver bank ready: {} hero chunks, max chunk = {:.2} MiB (< 2048 MiB i32::MAX)",
        receiver.bank.chunks.len(),
        max_chunk_size as f64 / (1024.0 * 1024.0)
    );

    // Scan real addons/ + optional env test VPKs via the production scanner.
    let (lib, scan_stats) = LocalModLibrary::scan_with_cache(
        &receiver.stock,
        &receiver.catalog,
        &receiver.sound_plans,
        &addons_dir,
        &scan_extra_lib,
        &receiver.policy,
        Some(&scan_cache),
    )
    .unwrap();
    println!(
        "[heavy_mod_receive_e2e] Scanned {} VPK(s) in {} ms (hits={}, misses={})",
        scan_stats.total_vpks, scan_stats.elapsed_ms, scan_stats.cache_hits, scan_stats.cache_misses
    );

    let all_mods: Vec<&LocalHeroMod> = lib.by_hero.values().flat_map(|v| v.iter()).collect();
    if all_mods.is_empty() {
        eprintln!("[heavy_mod_receive_e2e] No hero mods found in addons/; skipping.");
        return;
    }

    // Verify zero unexpected safety/corrupt rejections among scanned mods.
    let mut unsafe_mods = Vec::new();
    for m in &all_mods {
        if !m.safety_ok || m.corrupt {
            unsafe_mods.push(m);
            println!(
                "[SCAN-UNSAFE] vpk={} hero={} name='{}' slice={:.2} MiB corrupt={} reason={:?}",
                vpk_file_label(&m.source_vpk_path),
                m.hero_slug,
                m.display_name,
                mib(m.slice_byte_size as usize),
                m.corrupt,
                m.safety_reason
            );
        }
    }

    // Enter match once on receiver.
    let _wait = receiver.on_match_found("heavy_stress_match_001".into());

    // Test every safe playable hero mod slice (covering all >30 MiB skins, >50-sound packs,
    // long ult/death audio mods, and all multi-hero pack slices).
    let mut candidates: Vec<&LocalHeroMod> = all_mods
        .iter()
        .copied()
        .filter(|m| !m.corrupt && m.safety_ok && m.slice_byte_size <= MAX_UNTRUSTED_VPK_BYTES as u64)
        .collect();
    candidates.sort_by(|a, b| {
        vpk_file_label(&a.source_vpk_path)
            .cmp(&vpk_file_label(&b.source_vpk_path))
            .then_with(|| a.hero_slug.cmp(&b.hero_slug))
    });

    println!(
        "\n[heavy_mod_receive_e2e] Testing {} safe playable hero mod slice(s) (skipped {} unsafe/corrupt)...",
        candidates.len(),
        unsafe_mods.len()
    );
    println!(
        "{:<16} {:<14} {:<30} {:>8} {:>8} {:>6} {:>6} {:<18} {:>8}",
        "VPK", "Hero", "Mod Name", "Raw MiB", "Zstd MiB", "Sounds", "Files", "Mounted (CDR)", "Status"
    );

    let mut tested_count = 0usize;
    let mut heavy_count = 0usize;
    let mut big_audio_count = 0usize;

    for hero_mod in &candidates {
        if hero_mod.slice_byte_size > 30 * 1024 * 1024 {
            heavy_count += 1;
        }
        if hero_mod.summary.sound_files.len() > 50 {
            big_audio_count += 1;
        }

        let (vpk_bytes, vpk_sha) = lib.export_hero_slice_vpk(hero_mod).unwrap_or_else(|e| {
            panic!(
                "export_hero_slice_vpk failed for {} ({}): {e}",
                vpk_file_label(&hero_mod.source_vpk_path),
                hero_mod.hero_slug
            )
        });

        let stats = run_receiver_roundtrip(
            &receiver,
            &sender_id.device_id,
            &hero_mod.hero_slug,
            &hero_mod.display_name,
            hero_mod.has_visuals,
            hero_mod.has_audio,
            &vpk_bytes,
            &vpk_sha,
        );

        let total_slice_files = hero_mod.summary.model_files.len()
            + hero_mod.summary.material_files.len()
            + hero_mod.summary.texture_files.len()
            + hero_mod.summary.sound_files.len()
            + hero_mod.summary.particle_files.len()
            + hero_mod.summary.other_files.len();

        let short_name: String = hero_mod.display_name.chars().take(28).collect();
        let cdr_summary = format!(
            "{}v/{}p/{}m/{}vo",
            stats.visual_files, stats.sfx_pcm16, stats.sfx_mp3, stats.vo_files
        );
        println!(
            "{:<16} {:<14} {:<30} {:>8.2} {:>8.2} {:>6} {:>6} {:<18} {:>8}",
            vpk_file_label(&hero_mod.source_vpk_path),
            hero_mod.hero_slug,
            short_name,
            mib(vpk_bytes.len()),
            mib(stats.zstd_bytes),
            hero_mod.summary.sound_files.len(),
            total_slice_files,
            cdr_summary,
            format!("OK({})", stats.total_active)
        );
        tested_count += 1;
    }

    assert!(
        tested_count > 0,
        "expected at least one safe hero mod to be tested through receiver pipeline"
    );

    // Test combined dual-mod slices (distinct Skin + Audio on the same hero, e.g. 4K skin + VO pack).
    let mut dual_candidates: Vec<(u64, &str, &LocalHeroMod, &LocalHeroMod)> = Vec::new();
    for (slug, mods) in &lib.by_hero {
        let best_skin = mods
            .iter()
            .filter(|m| !m.corrupt && m.skin_safety_ok && m.has_visuals)
            .max_by_key(|m| (m.pack_hero_count <= 1, m.slice_byte_size));
        let best_audio = mods
            .iter()
            .filter(|m| !m.corrupt && m.audio_safety_ok && m.has_audio)
            .filter(|m| best_skin.is_none_or(|s| s.id != m.id))
            .max_by_key(|m| (m.pack_hero_count <= 1, m.slice_byte_size));
        if let (Some(skin), Some(audio)) = (best_skin, best_audio) {
            let est_total = skin.slice_byte_size.saturating_add(audio.slice_byte_size);
            if est_total <= MAX_UNTRUSTED_VPK_BYTES as u64 {
                dual_candidates.push((est_total, slug.as_str(), skin, audio));
            }
        }
    }
    dual_candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));

    println!(
        "\n[heavy_mod_receive_e2e] Testing {} combined Skin+Audio dual-mod slice(s) (top 5 heaviest)...",
        dual_candidates.len().min(5)
    );
    let mut dual_tested = 0usize;
    for (_, slug, skin, audio) in dual_candidates.into_iter().take(5) {
        let (vpk_bytes, vpk_sha) = lib
            .export_combined_hero_slice_vpk(Some(skin), Some(audio))
            .unwrap_or_else(|e| {
                panic!(
                    "export_combined_hero_slice_vpk failed for '{slug}' ({} + {}): {e}",
                    vpk_file_label(&skin.source_vpk_path),
                    vpk_file_label(&audio.source_vpk_path)
                )
            });
        if vpk_bytes.len() > MAX_UNTRUSTED_VPK_BYTES {
            continue;
        }
        let combined_name = format!("{} + {}", skin.display_name, audio.display_name);
        let stats = run_receiver_roundtrip(
            &receiver,
            &sender_id.device_id,
            slug,
            &combined_name,
            true,
            true,
            &vpk_bytes,
            &vpk_sha,
        );
        println!(
            "[DUAL-OK] hero={:<12} skin={:<14} audio={:<14} raw={:>6.2} MiB zstd={:>6.2} MiB mounted={} ({}v/{}a: {}p/{}m/{}vo)",
            slug,
            vpk_file_label(&skin.source_vpk_path),
            vpk_file_label(&audio.source_vpk_path),
            mib(vpk_bytes.len()),
            mib(stats.zstd_bytes),
            stats.total_active,
            stats.visual_files,
            stats.audio_files,
            stats.sfx_pcm16,
            stats.sfx_mp3,
            stats.vo_files
        );
        dual_tested += 1;
    }

    println!(
        "\n[heavy_mod_receive_e2e] DONE: verified {tested_count} hero slices ({heavy_count} >30 MiB, {big_audio_count} >50 sounds) + {dual_tested} combined dual-mod slices; all chunks <= 2 GiB."
    );
    receiver.on_match_ended();
}

#[test]
fn real_rem_bank_layout() {
    let Some(stock_path) = env_test_vpk_path("GLAMOUR_TEST_STOCK_VPK") else {
        eprintln!("Skipping bank survey without stock VPK");
        return;
    };
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-fixtures")
        .join(format!("bank-{}", DeviceIdentity::generate().device_id));
    let _cleanup = TempDirGuard(base.clone());
    let rx_addons = base.join("addons");
    let rx_library = base.join("library");
    let rx_cache = base.join("cache");
    std::fs::create_dir_all(&rx_addons).unwrap();
    std::fs::create_dir_all(&rx_library).unwrap();
    let start = Instant::now();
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
    let elapsed = start.elapsed();
    let size = receiver.bank.dir_vpk_bytes.len();
    eprintln!("bank size {size} bytes, initialization {elapsed:?}");
    assert!(elapsed < Duration::from_secs(6));
    assert!(size < 16 * 1024 * 1024);
    let Some(full) = env_test_vpk_path("GLAMOUR_TEST_FULL_MOD") else {
        eprintln!("Skipping full Rem round trip without full VPK");
        return;
    };
    std::fs::copy(full, rx_library.join("rem.vpk")).unwrap();
    let (lib, _) = LocalModLibrary::scan_with_cache(
        &stock, &receiver.catalog, &receiver.sound_plans, &rx_addons, &rx_library,
        &receiver.policy, None,
    ).unwrap();
    let skin = &lib.by_hero["familiar"][0];
    assert!(skin.skin_safety_ok, "{:?}", skin.safety_notes);
    let (bytes, sha) = lib.export_hero_slice_vpk(skin).unwrap();
    let slice = VpkArchive::open_untrusted_inline_from_slice(&bytes, MAX_UNTRUSTED_VPK_BYTES).unwrap();
    let plan = &receiver.sound_plans["familiar"];
    let audio = plan.exportable_paths(&slice);
    for path in slice.entries.keys() {
        assert!(audio.contains(path) || [".vmdl_c", ".vmesh_c", ".vmat_c", ".vtex_c"]
            .iter().any(|ext| path.ends_with(ext)), "unserved asset {path}");
    }
    receiver.on_match_found("rem".into());
    run_receiver_roundtrip(&receiver, &sender_id.device_id, "familiar", "Rem",
        true, skin.has_audio, &bytes, &sha);
    let active = receiver.bank.active_hero_state("familiar").unwrap();
    let read = |path: &str, length| {
        let (idx, slot) = receiver.bank.locate_slot("familiar", path).unwrap();
        receiver.bank.read_logical_slot(idx, slot, length)
    };
    let mut models = 0;
    let mut textures = 0;
    for path in slice.entries.keys().filter(|p| p.starts_with("models/abilities/familiar/")) {
        let raw = slice.read_entry(path).unwrap();
        if path.ends_with(".vmdl_c") {
            models += 1;
            let mounted = &active.files[path];
            assert!(read(path, mounted.len()) == **mounted);
            assert!(**mounted != stock.read_entry(path).unwrap());
        } else if path.ends_with(".vtex_c") {
            textures += 1;
            assert!(active.files.iter().any(|(p, b)| p.contains("/aux_tex_") && **b == raw), "missing {path}");
        }
    }
    assert_eq!((models, textures), (2, 5));
    let mut roots = Vec::new();
    for (path, file) in &active.files {
        if path.starts_with("models/abilities/familiar/") {
            roots.push(path);
            if path.ends_with(".vmat_c") {
                assert!(VrfResource::parse(file).unwrap().rerl_entries().unwrap()
                    .iter().any(|r| r.path.contains("/aux_tex_")));
            }
        }
    }
    assert!(roots.len() > models);
    receiver.on_match_ended();
    receiver.bank.reset_visual_read_tracker();
    for path in roots {
        let vanilla = stock.read_entry(path).unwrap();
        assert!(read(path, vanilla.len()) == vanilla, "stock fallback {path}");
    }
}
