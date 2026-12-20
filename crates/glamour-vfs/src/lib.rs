#[cfg(target_os = "linux")]
pub mod fuse_fs;
pub mod gameinfo;
pub mod layout;
pub mod webdav;
pub mod windows_mount;
pub mod winfsp_fs;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("VRF error: {0}")]
    Vrf(#[from] glamour_vrf::Error),
    #[error("virtual VPK layout error: {0}")]
    Layout(String),
    #[error("gameinfo.gi error: {0}")]
    GameInfo(String),
}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    use std::fs::File;
    use std::io::Read;
    #[cfg(target_os = "linux")]
    use std::io::{Seek, SeekFrom};
    use std::path::Path;
    use std::sync::Arc;

    use glamour_vrf::remap::{HeroRootPaths, remap_hero_mod};
    use glamour_vrf::vpk::VpkArchive;
    use glamour_vrf::vrf::VrfResource;

    #[cfg(target_os = "linux")]
    use crate::fuse_fs::GlamourFuseFs;
    use crate::gameinfo::{PatchOutcome, install_glamour_search_path, remove_glamour_search_path};
    use crate::layout::{HeroActiveState, VirtualVpkBank};
    use glamour_vrf::{discover_stock_vpk_path, env_test_vpk_path};

    #[test]
    fn gameinfo_patch_and_remove_preserves_pgi_and_addons() {
        let tmp = std::env::temp_dir().join(format!("glamour_gi_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let sample = "\"GameInfo\"\n{\n\tPGIVersion \"ABC123\"\n\tSearchPaths\n\t{\n\t\tMod citadel\n\t\tGame citadel/addons\n\t\tGame citadel\n\t}\n}\n";
        std::fs::write(tmp.join("gameinfo.gi"), sample).unwrap();

        let r1 = install_glamour_search_path(&tmp, "2026-12-08").unwrap();
        assert!(matches!(r1, PatchOutcome::Installed { backup_path: Some(_) }));
        assert!(tmp.join("gameinfo.gi.bak-2026-12-08").exists());

        let patched = std::fs::read_to_string(tmp.join("gameinfo.gi")).unwrap();
        let sync_pos = patched.find("citadel/glamour").unwrap();
        let addons_pos = patched.find("citadel/addons").unwrap();
        assert!(sync_pos < addons_pos, "glamour must precede addons");
        assert!(patched.contains("PGIVersion \"ABC123\""));

        // Idempotent second call.
        assert_eq!(
            install_glamour_search_path(&tmp, "2026-12-08").unwrap(),
            PatchOutcome::AlreadyInstalled
        );

        // Clean removal restores original content identically.
        assert!(remove_glamour_search_path(&tmp).unwrap());
        let restored = std::fs::read_to_string(tmp.join("gameinfo.gi")).unwrap();
        assert_eq!(restored, sample);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn gameinfo_replaces_and_removes_legacy_synclock_search_path() {
        let tmp = std::env::temp_dir().join(format!("glamour_gi_legacy_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let legacy = "\"GameInfo\"\n{\n\tPGIVersion \"ABC123\"\n\tSearchPaths\n\t{\n\t\tMod citadel\n\t\tGame citadel/synclock\n\t\tGame citadel/addons\n\t\tGame citadel\n\t}\n}\n";
        std::fs::write(tmp.join("gameinfo.gi"), legacy).unwrap();

        // Installing Glamour strips the stale legacy citadel/synclock entry and inserts citadel/glamour.
        let r1 = install_glamour_search_path(&tmp, "2026-12-09").unwrap();
        assert!(matches!(r1, PatchOutcome::Installed { .. }));
        let patched = std::fs::read_to_string(tmp.join("gameinfo.gi")).unwrap();
        assert!(patched.contains("citadel/glamour"));
        assert!(!patched.contains("citadel/synclock"));

        // Removal also cleans up both legacy citadel/synclock and citadel/glamour entries.
        std::fs::write(tmp.join("gameinfo.gi"), legacy).unwrap();
        assert!(remove_glamour_search_path(&tmp).unwrap());
        let cleaned = std::fs::read_to_string(tmp.join("gameinfo.gi")).unwrap();
        assert!(!cleaned.contains("citadel/synclock"));
        assert!(!cleaned.contains("citadel/glamour"));

        // Mountpoint cleanup also cleans legacy `<citadel>/synclock/pak01_dir.vpk` while leaving user files untouched.
        std::fs::create_dir_all(tmp.join("synclock")).unwrap();
        std::fs::write(tmp.join("synclock/pak01_dir.vpk"), b"VPK").unwrap();
        crate::windows_mount::cleanup_glamour_mountpoint(&tmp).unwrap();
        assert!(!tmp.join("synclock").exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// End-to-end FUSE `direct_io` breakthrough verification:
    /// Holds ONE open `O_RDONLY` file handle on `pak01_001.vpk` & `pak01_002.vpk` (simulating
    /// Deadlock's cached `CPackedStore` chunk handle) while flipping State A (vanilla) ->
    /// State B (`swedish-calico` @ r0 + `ed-edd-n-eddy` Abrams @ r0) -> State C (r1) -> vanilla!
    #[cfg(target_os = "linux")]
    #[test]
    fn fuse_direct_io_live_hotswap_on_held_fd_with_real_deadlock_mods() {
        let (Some(stock_path), Some(calico_path), Some(ed_path)) = (
            discover_stock_vpk_path(),
            env_test_vpk_path("GLAMOUR_TEST_SKIN_VPK"),
            env_test_vpk_path("GLAMOUR_TEST_SFX_VPK"),
        ) else {
            return;
        };

        let stock = VpkArchive::open(stock_path).unwrap();
        let calico_mod = VpkArchive::open(calico_path).unwrap();
        let ed_mod = VpkArchive::open(ed_path).unwrap();

        let calico = HeroRootPaths {
            slug: "nano".into(),
            model_vmdl_c: Some("models/heroes_staging/nano/nano_v2/nano.vmdl_c".into()),
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        let abrams = HeroRootPaths {
            slug: "abrams".into(),
            model_vmdl_c: None,
            hero_soundevents_c: Some("soundevents/hero/abrams.vsndevts_c".into()),
            vo_soundevents_c: None,
        };

        let bank = Arc::new(
            VirtualVpkBank::build(&stock, &[calico.clone(), abrams.clone()], 4, false).unwrap(),
        );

        let mountpoint = std::env::temp_dir().join(format!("glamour_fuse_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&mountpoint);
        let session = GlamourFuseFs::spawn_mount(Arc::clone(&bank), &mountpoint).unwrap();

        // Parse mounted pak01_dir.vpk through the real VPK reader!
        let mounted_vpk = VpkArchive::open(mountpoint.join("pak01_dir.vpk")).unwrap();
        let nano_entry = mounted_vpk
            .get("models/heroes_staging/nano/nano_v2/nano.vmdl_c")
            .unwrap();
        let abrams_entry = mounted_vpk
            .get("soundevents/hero/abrams.vsndevts_c")
            .unwrap();

        // Hold persistent O_RDONLY handles open across EVERY swap (just like Source 2 CPackedStore!).
        let mut nano_fd = File::open(mountpoint.join("pak01_001.vpk")).unwrap();
        let mut abrams_fd = File::open(mountpoint.join("pak01_002.vpk")).unwrap();

        let read_exact_slot = |fd: &mut File, off: u32, len: u32| -> Vec<u8> {
            fd.seek(SeekFrom::Start(off as u64)).unwrap();
            let mut buf = vec![0u8; len as usize];
            fd.read_exact(&mut buf).unwrap();
            buf
        };

        // --- STATE A: VANILLA ---
        let raw_nano_a = read_exact_slot(&mut nano_fd, nano_entry.entry_offset, nano_entry.entry_length);
        assert_eq!(raw_nano_a.len(), nano_entry.entry_length as usize);
        let vrf_nano_a = VrfResource::parse(&raw_nano_a).unwrap();
        // Vanilla model references stock nanov2_body.vmat (NOT glamour slot)
        assert!(
            vrf_nano_a
                .rerl_entries()
                .unwrap()
                .iter()
                .all(|e| !e.path.contains("glamour"))
        );

        let raw_abr_a =
            read_exact_slot(&mut abrams_fd, abrams_entry.entry_offset, abrams_entry.entry_length);
        let vrf_abr_a = VrfResource::parse(&raw_abr_a).unwrap();
        assert!(
            vrf_abr_a
                .kv3_strings_in(b"DATA")
                .unwrap()
                .iter()
                .all(|s| !s.contains("glamour"))
        );

        // --- STATE B: HOT-SWAP TO SWEDISH CALICO (r0) + ED EDD N EDDY ABRAMS (r0) ---
        let cal_r0 = remap_hero_mod(&stock, &calico_mod, &calico, 0).unwrap();
        let abr_r0 = remap_hero_mod(&stock, &ed_mod, &abrams, 0).unwrap();
        bank.set_hero_state(
            "nano",
            HeroActiveState::from_bundle("swedish-calico@r0", 0, &cal_r0),
        )
        .unwrap();
        bank.set_hero_state(
            "abrams",
            HeroActiveState::from_bundle("ed-edd-n-eddy@r0", 0, &abr_r0),
        )
        .unwrap();

        // Read from THE EXACT SAME ALREADY-OPEN FDs — FOPEN_DIRECT_IO must bypass kernel page cache!
        let raw_nano_b = read_exact_slot(&mut nano_fd, nano_entry.entry_offset, nano_entry.entry_length);
        let vrf_nano_b = VrfResource::parse(&raw_nano_b).unwrap();
        assert!(
            vrf_nano_b
                .rerl_entries()
                .unwrap()
                .iter()
                .any(|e| e.path.starts_with("models/glamour/nano/r0/mat_")),
            "held fd did not observe live hot-swap to swedish-calico@r0!"
        );

        // Also verify slotted material & texture read cleanly through the mounted VPK!
        let mat0_entry = mounted_vpk
            .get("models/glamour/nano/r0/mat_00.vmat_c")
            .unwrap();
        let mat0_raw = read_exact_slot(&mut nano_fd, mat0_entry.entry_offset, mat0_entry.entry_length);
        let mat0_vrf = VrfResource::parse(&mat0_raw).unwrap();
        assert!(
            mat0_vrf
                .rerl_entries()
                .unwrap()
                .iter()
                .any(|e| e.path.starts_with("models/glamour/nano/r0/tex_"))
        );

        let raw_abr_b =
            read_exact_slot(&mut abrams_fd, abrams_entry.entry_offset, abrams_entry.entry_length);
        let vrf_abr_b = VrfResource::parse(&raw_abr_b).unwrap();
        assert!(
            vrf_abr_b
                .kv3_strings_in(b"DATA")
                .unwrap()
                .iter()
                .any(|s| s.starts_with("sounds/glamour/abrams/r0/sfx_")),
            "held fd did not observe live hot-swap to ed-edd-n-eddy@r0!"
        );

        // --- STATE C: ROTATE TO GENERATION r1 ON HELD FDs ---
        let cal_r1 = remap_hero_mod(&stock, &calico_mod, &calico, 1).unwrap();
        let abr_r1 = remap_hero_mod(&stock, &ed_mod, &abrams, 1).unwrap();
        bank.set_hero_state(
            "nano",
            HeroActiveState::from_bundle("swedish-calico@r1", 1, &cal_r1),
        )
        .unwrap();
        bank.set_hero_state(
            "abrams",
            HeroActiveState::from_bundle("ed-edd-n-eddy@r1", 1, &abr_r1),
        )
        .unwrap();

        let raw_nano_c = read_exact_slot(&mut nano_fd, nano_entry.entry_offset, nano_entry.entry_length);
        let vrf_nano_c = VrfResource::parse(&raw_nano_c).unwrap();
        assert!(
            vrf_nano_c
                .rerl_entries()
                .unwrap()
                .iter()
                .any(|e| e.path.starts_with("models/glamour/nano/r1/mat_"))
        );

        let raw_abr_c =
            read_exact_slot(&mut abrams_fd, abrams_entry.entry_offset, abrams_entry.entry_length);
        let vrf_abr_c = VrfResource::parse(&raw_abr_c).unwrap();
        assert!(
            vrf_abr_c
                .kv3_strings_in(b"DATA")
                .unwrap()
                .iter()
                .any(|s| s.starts_with("sounds/glamour/abrams/r1/sfx_"))
        );

        // --- FLIP BACK TO VANILLA ---
        bank.set_hero_state("nano", HeroActiveState::vanilla()).unwrap();
        let raw_nano_back =
            read_exact_slot(&mut nano_fd, nano_entry.entry_offset, nano_entry.entry_length);
        let vrf_nano_back = VrfResource::parse(&raw_nano_back).unwrap();
        assert!(
            vrf_nano_back
                .rerl_entries()
                .unwrap()
                .iter()
                .all(|e| !e.path.contains("glamour"))
        );

        drop(nano_fd);
        drop(abrams_fd);
        drop(session);
        let _ = std::fs::remove_dir_all(&mountpoint);
    }

    #[test]
    fn sound_event_root_waits_for_sync_then_keeps_the_first_result() {
        use std::time::{Duration, Instant};

        let path = "soundevents/hero/nano.vsndevts_c";
        let stock = build_synthetic_in_memory_vpk(&[(path, b"stock")]);
        let hero = HeroRootPaths {
            slug: "nano".into(),
            model_vmdl_c: None,
            hero_soundevents_c: Some(path.into()),
            vo_soundevents_c: None,
        };
        let bank = VirtualVpkBank::build(&stock, &[hero], 1, false).unwrap();
        let (chunk, slot) = bank.locate_slot("nano", path).unwrap();
        bank.begin_match_visual_reads();
        let deadline = Instant::now() + Duration::from_secs(3);
        bank.begin_match_handshake(deadline);
        assert!(bank.try_read_chunk_nonblocking(chunk, slot.offset, 5).is_none());
        bank.begin_hero_sync("nano", deadline);
        bank.release_match_handshake();
        assert!(bank.try_read_chunk_nonblocking(chunk, slot.offset, 5).is_none());
        assert!(!bank.has_waiting_visual_read("nano"));
        let peer = HeroActiveState::from_files("peer", 0, [(path.into(), b"audio".to_vec())].into());
        bank.set_hero_state("nano", peer).unwrap();
        assert!(!bank.complete_hero_sync("nano"));
        assert_eq!(bank.read_chunk(chunk, slot.offset, 5), b"audio");
        bank.set_hero_state("nano", HeroActiveState::vanilla()).unwrap();
        assert_eq!(bank.read_chunk(chunk, slot.offset, 5), b"audio");

        bank.begin_match_visual_reads();
        bank.begin_hero_sync("nano", Instant::now());
        assert_eq!(bank.read_chunk(chunk, slot.offset, 5), b"audio");
        assert!(bank.complete_hero_sync("nano"));
    }

    #[test]
    fn fresh_hero_state_resets_usage_while_pinned_reads_keep_the_original_flag() {
        use std::sync::atomic::Ordering;

        let path = "models/heroes/nano/nano.vmdl_c";
        let stock = build_synthetic_in_memory_vpk(&[(path, b"stock")]);
        let hero = HeroRootPaths {
            slug: "nano".into(),
            model_vmdl_c: Some(path.into()),
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        let bank = VirtualVpkBank::build(&stock, &[hero], 1, false).unwrap();
        let (chunk, slot) = bank.locate_slot("nano", path).unwrap();
        let fresh = || HeroActiveState::from_files("peer", 0, [(path.into(), b"skin".to_vec())].into());
        bank.begin_match_visual_reads();
        let early = fresh();
        let used = Arc::clone(&early.visual_used);
        bank.set_hero_state("nano", early).unwrap();
        assert_eq!(bank.read_chunk(chunk, slot.offset, 4), b"skin");
        assert!(used.swap(false, Ordering::Relaxed));

        // A caller finalizing the same mount must keep the original flag.
        bank.set_hero_state("nano", fresh()).unwrap();
        let active = bank.active_hero_state("nano").unwrap();
        assert_eq!(bank.read_chunk(chunk, slot.offset, 4), b"skin");
        assert!(used.load(Ordering::Relaxed));
        assert!(!active.visual_used.load(Ordering::Relaxed));
    }

    #[test]
    fn hero_sync_gate_waits_for_completion_and_falls_back_cleanly_on_timeout() {
        let Some(stock_path) = discover_stock_vpk_path() else {
            return;
        };
        use std::time::{Duration, Instant};

        let stock = VpkArchive::open(stock_path).unwrap();
        let calico = HeroRootPaths {
            slug: "nano".into(),
            model_vmdl_c: Some("models/heroes_staging/nano/nano_v2/nano.vmdl_c".into()),
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        let bank = Arc::new(VirtualVpkBank::build(&stock, &[calico], 2, false).unwrap());

        // Case 1: Timeout expires -> read_chunk returns vanilla cleanly and flags missed_window.
        bank.begin_hero_sync("nano", Instant::now() + Duration::from_millis(40));
        let t0 = Instant::now();
        let bytes = bank.read_chunk(0, 0, 16);
        assert!(t0.elapsed() >= Duration::from_millis(30));
        assert_eq!(bytes.len(), 16);
        assert!(bank.complete_hero_sync("nano"), "expected missed_window=true after timeout");

        // Case 2: Background thread completes before deadline -> immediate wakeup!
        bank.begin_hero_sync("nano", Instant::now() + Duration::from_secs(3));
        let b2 = Arc::clone(&bank);
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            assert!(!b2.complete_hero_sync("nano"));
        });
        let t1 = Instant::now();
        let bytes2 = bank.read_chunk(0, 0, 16);
        handle.join().unwrap();
        assert_eq!(bytes2.len(), 16);
        assert!(t1.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn loopback_webdav_serves_propfind_and_range_reads_across_live_swap() {
        let (Some(stock_path), Some(calico_path)) = (
            discover_stock_vpk_path(),
            env_test_vpk_path("GLAMOUR_TEST_SKIN_VPK"),
        ) else {
            return;
        };
        use std::io::Write;
        use std::net::TcpStream;
        use crate::webdav::spawn_loopback_webdav;

        let stock = VpkArchive::open(stock_path).unwrap();
        let calico_mod = VpkArchive::open(calico_path).unwrap();
        let calico = HeroRootPaths {
            slug: "nano".into(),
            model_vmdl_c: Some("models/heroes_staging/nano/nano_v2/nano.vmdl_c".into()),
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        let bank = Arc::new(VirtualVpkBank::build(&stock, std::slice::from_ref(&calico), 2, false).unwrap());
        let dav = spawn_loopback_webdav(Arc::clone(&bank), 0).unwrap();

        let http_req = |req: &str| -> Vec<u8> {
            let mut s = TcpStream::connect(dav.addr).unwrap();
            s.write_all(req.as_bytes()).unwrap();
            let mut resp = Vec::new();
            s.read_to_end(&mut resp).unwrap();
            resp
        };

        let prop = String::from_utf8(http_req(
            "PROPFIND / HTTP/1.1\r\nHost: 127.0.0.1\r\nDepth: 1\r\n\r\n",
        ))
        .unwrap();
        assert!(prop.contains("207 Multi-Status"));
        assert!(prop.contains("pak01_dir.vpk"));
        assert!(prop.contains("pak01_001.vpk"));

        let get_first = |header: &str| -> Vec<u8> {
            let resp = http_req(header);
            let split = resp.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
            resp[split + 4..].to_vec()
        };

        let vanilla_hdr = get_first("GET /pak01_001.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=0-15\r\n\r\n");
        let vanilla_size = u32::from_le_bytes(vanilla_hdr[0..4].try_into().unwrap());

        let cal_r0 = remap_hero_mod(&stock, &calico_mod, &calico, 0).unwrap();
        bank.set_hero_state("nano", HeroActiveState::from_bundle("swedish@r0", 0, &cal_r0))
            .unwrap();

        let mod_hdr = get_first("GET /pak01_001.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=0-15\r\n\r\n");
        let mod_size = u32::from_le_bytes(mod_hdr[0..4].try_into().unwrap());
        assert_ne!(vanilla_size, mod_size, "WebDAV Range read must serve live swapped bytes");

        // Also verify `/glamour/` path prefix serves identical live swapped bytes!
        let glamour_hdr = get_first(
            "GET /glamour/pak01_001.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=0-15\r\n\r\n",
        );
        assert_eq!(glamour_hdr, mod_hdr);

        dav.stop();
    }

    fn build_synthetic_stock_vpk(dir: &Path) -> VpkArchive {
        use glamour_vrf::vpk::build_vpk_v2_dir;

        std::fs::create_dir_all(dir).unwrap();
        let bytes = build_vpk_v2_dir(&[], &[]).unwrap();
        let path = dir.join("pak01_dir.vpk");
        std::fs::write(&path, bytes).unwrap();
        VpkArchive::open(path).unwrap()
    }

    #[test]
    fn webdav_glamour_routes_propfind_options_head_range_and_404() {
        use std::collections::BTreeMap;
        use std::io::Write;
        use std::net::TcpStream;

        use crate::webdav::spawn_loopback_webdav;

        let tmp = std::env::temp_dir().join(format!("glamour_dav_routes_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let stock = build_synthetic_stock_vpk(&tmp);

        let mut static_inline = BTreeMap::new();
        static_inline.insert(
            "panorama/layout/glamour_menu.xml".to_string(),
            b"<root><Label text=\"Glamour\"/></root>".to_vec(),
        );
        let hero = HeroRootPaths {
            slug: "nano".into(),
            model_vmdl_c: None,
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        let bank = Arc::new(
            VirtualVpkBank::build_with_static(&stock, &[hero], &static_inline, 2, false).unwrap(),
        );

        let mut mod_files = BTreeMap::new();
        let mat_payload = b"GLAMOUR_MAT_PAYLOAD_0123456789ABCDEF".to_vec();
        mod_files.insert(
            "models/glamour/nano/r0/mat_00.vmat_c".to_string(),
            mat_payload.clone(),
        );
        bank.set_hero_state("nano", HeroActiveState::from_files("test-mat@r0", 0, mod_files))
            .unwrap();

        let dav = spawn_loopback_webdav(Arc::clone(&bank), 0).unwrap();
        assert_eq!(
            dav.unc_glamour_dir(),
            format!(r"\\127.0.0.1@{}\DavWWWRoot\glamour", dav.addr.port())
        );

        let http_req = |req: &str| -> Vec<u8> {
            let mut s = TcpStream::connect(dav.addr).unwrap();
            s.write_all(req.as_bytes()).unwrap();
            let mut resp = Vec::new();
            s.read_to_end(&mut resp).unwrap();
            resp
        };
        let split_resp = |raw: Vec<u8>| -> (String, Vec<u8>) {
            let idx = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
            (
                String::from_utf8(raw[..idx].to_vec()).unwrap(),
                raw[idx + 4..].to_vec(),
            )
        };

        // OPTIONS includes DAV: 1 and MS-Author-Via: DAV
        let (opt_hdr, _) = split_resp(http_req(
            "OPTIONS /glamour/ HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        ));
        assert!(opt_hdr.contains("200 OK"));
        assert!(opt_hdr.contains("DAV: 1"));
        assert!(opt_hdr.contains("MS-Author-Via: DAV"));

        // PROPFIND / lists /glamour/, /pak01_dir.vpk, and /pak01_001.vpk
        let (pf_root_hdr, pf_root_body) = split_resp(http_req(
            "PROPFIND / HTTP/1.1\r\nHost: 127.0.0.1\r\nDepth: 1\r\n\r\n",
        ));
        let pf_root_xml = String::from_utf8(pf_root_body).unwrap();
        assert!(pf_root_hdr.contains("207 Multi-Status"));
        assert!(pf_root_xml.contains("<D:href>/glamour/</D:href>"));
        assert!(pf_root_xml.contains("<D:href>/pak01_dir.vpk</D:href>"));
        assert!(pf_root_xml.contains("<D:href>/pak01_001.vpk</D:href>"));

        // PROPFIND /glamour/ with XML body + Content-Length (mimicking Windows mrxdav.sys)
        let pf_req_body = "<?xml version=\"1.0\"?><D:propfind xmlns:D=\"DAV:\"><D:allprop/></D:propfind>";
        let (pf_sc_hdr, pf_sc_body) = split_resp(http_req(&format!(
            "PROPFIND /glamour/ HTTP/1.1\r\nHost: 127.0.0.1\r\nDepth: 1\r\nContent-Length: {}\r\n\r\n{}",
            pf_req_body.len(),
            pf_req_body
        )));
        let pf_sc_xml = String::from_utf8(pf_sc_body).unwrap();
        assert!(pf_sc_hdr.contains("207 Multi-Status"));
        assert!(pf_sc_xml.contains("<D:href>/glamour/</D:href>"));
        assert!(pf_sc_xml.contains("<D:href>/glamour/pak01_dir.vpk</D:href>"));
        assert!(pf_sc_xml.contains("<D:href>/glamour/pak01_001.vpk</D:href>"));

        // PROPFIND /glamour with Depth: 0 returns only the collection itself (no children)
        let (pf_d0_hdr, pf_d0_body) = split_resp(http_req(
            "PROPFIND /glamour HTTP/1.1\r\nHost: 127.0.0.1\r\nDepth: 0\r\n\r\n",
        ));
        let pf_d0_xml = String::from_utf8(pf_d0_body).unwrap();
        assert!(pf_d0_hdr.contains("207 Multi-Status"));
        assert!(pf_d0_xml.contains("<D:href>/glamour/</D:href>"));
        assert!(!pf_d0_xml.contains("pak01_dir.vpk"));

        // PROPFIND /DavWWWRoot/glamour/ preserves DavWWWRoot prefix
        let (pf_dav_hdr, pf_dav_body) = split_resp(http_req(
            "PROPFIND /DavWWWRoot/glamour/ HTTP/1.1\r\nHost: 127.0.0.1\r\nDepth: 1\r\n\r\n",
        ));
        let pf_dav_xml = String::from_utf8(pf_dav_body).unwrap();
        assert!(pf_dav_hdr.contains("207 Multi-Status"));
        assert!(pf_dav_xml.contains("<D:href>/DavWWWRoot/glamour/pak01_dir.vpk</D:href>"));

        // PROPFIND & GET on non-existent or traversal paths return 404 Not Found
        let (nf1, _) = split_resp(http_req(
            "PROPFIND /glamour/desktop.ini HTTP/1.1\r\nHost: 127.0.0.1\r\nDepth: 0\r\n\r\n",
        ));
        assert!(nf1.contains("404 Not Found"));
        let (nf2, _) = split_resp(http_req(
            "GET /glamour/../pak01_dir.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        ));
        assert!(nf2.contains("404 Not Found"));
        let (nf3, _) = split_resp(http_req(
            "GET /otherdir/pak01_dir.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        ));
        assert!(nf3.contains("404 Not Found"));

        // HEAD & GET on /glamour/pak01_dir.vpk
        let (head_hdr, head_body) = split_resp(http_req(
            "HEAD /glamour/pak01_dir.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        ));
        assert!(head_hdr.contains("200 OK"));
        assert!(head_hdr.contains(&format!("Content-Length: {}", bank.dir_vpk_bytes.len())));
        assert!(head_body.is_empty());

        let (get_dir_hdr, get_dir_body) = split_resp(http_req(
            "GET /glamour/pak01_dir.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        ));
        assert!(get_dir_hdr.contains("200 OK"));
        assert_eq!(get_dir_body.as_slice(), bank.dir_vpk_bytes.as_slice());

        // Range read on /glamour/pak01_001.vpk returns active modded slot payload
        let (range_hdr, range_body) = split_resp(http_req(&format!(
            "GET /glamour/pak01_001.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=0-{}\r\n\r\n",
            mat_payload.len() - 1
        )));
        assert!(range_hdr.contains("206 Partial Content"));
        assert_eq!(range_body, mat_payload);

        // Suffix range `bytes=-4` works on /glamour/pak01_dir.vpk
        let (suf_hdr, suf_body) = split_resp(http_req(
            "GET /glamour/pak01_dir.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=-4\r\n\r\n",
        ));
        assert!(suf_hdr.contains("206 Partial Content"));
        assert_eq!(
            suf_body.as_slice(),
            &bank.dir_vpk_bytes[bank.dir_vpk_bytes.len() - 4..]
        );

        // Invalid range returns 416 Range Not Satisfiable
        let (bad_range_hdr, _) = split_resp(http_req(
            "GET /glamour/pak01_dir.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=999999999-\r\n\r\n",
        ));
        assert!(bad_range_hdr.contains("416 Range Not Satisfiable"));

        dav.stop();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn windows_mount_compact_fallback_and_raii_lifecycle() {
        use std::collections::BTreeMap;

        use crate::windows_mount::{
            WindowsMountMode, WindowsMountSession, materialize_compact_fallback,
        };

        let tmp = std::env::temp_dir().join(format!("glamour_winmount_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let stock = build_synthetic_stock_vpk(&tmp.join("stock"));

        let mut static_inline = BTreeMap::new();
        let ui_xml = b"<root><Panel id=\"GlamourHud\"/></root>".to_vec();
        static_inline.insert("panorama/layout/glamour_hud.xml".to_string(), ui_xml.clone());

        let nano = HeroRootPaths {
            slug: "nano".into(),
            model_vmdl_c: None,
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        let abrams = HeroRootPaths {
            slug: "abrams".into(),
            model_vmdl_c: None,
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        let bank = Arc::new(
            VirtualVpkBank::build_with_static(&stock, &[nano, abrams], &static_inline, 2, false)
                .unwrap(),
        );

        let mat_bytes = b"COMPACT_FALLBACK_MATERIAL_BYTES_12345".to_vec();
        let mut active_files = BTreeMap::new();
        active_files.insert(
            "models/glamour/nano/r0/mat_00.vmat_c".to_string(),
            mat_bytes.clone(),
        );
        bank.set_hero_state("nano", HeroActiveState::from_files("nano-mat@r0", 0, active_files))
            .unwrap();

        // 1. Direct `materialize_compact_fallback` produces a tiny valid self-contained VPK.
        let out_dir = tmp.join("compact_out");
        let report = materialize_compact_fallback(&bank, &out_dir).unwrap();
        assert_eq!(report.active_heroes, 1);
        assert_eq!(report.static_entries, 1);
        assert_eq!(report.active_mod_entries, 1);
        assert_eq!(report.entry_count, 2);
        assert!(report.dir_vpk_bytes < 4096, "compact VPK should not contain dense zero padding");

        let compact_vpk = VpkArchive::open(&report.dir_vpk_path).unwrap();
        assert_eq!(
            compact_vpk.read_entry("panorama/layout/glamour_hud.xml").unwrap(),
            ui_xml
        );
        assert_eq!(
            compact_vpk
                .read_entry("models/glamour/nano/r0/mat_00.vmat_c")
                .unwrap(),
            mat_bytes
        );
        assert_eq!(compact_vpk.entries.len(), 2);

        // 2. Simulated WebDAV failure falls back seamlessly to DirectMaterialized and cleans up on Drop.
        let citadel_fb = tmp.join("citadel_fallback");
        std::fs::create_dir_all(&citadel_fb).unwrap();
        {
            let mut session = WindowsMountSession::mount_with_connector(
                Arc::clone(&bank),
                &citadel_fb,
                |_, unc, _| {
                    assert!(unc.starts_with(r"\\127.0.0.1@"));
                    assert!(unc.ends_with(r"\DavWWWRoot\glamour"));
                    Err("simulated WebClient disabled".into())
                },
            )
            .unwrap();
            assert_eq!(session.mode(), &WindowsMountMode::DirectMaterialized);
            assert_eq!(session.fallback_reason(), Some("simulated WebClient disabled"));
            let dir_vpk = citadel_fb.join("glamour/pak01_dir.vpk");
            assert!(dir_vpk.exists());

            // Place an unrelated user file inside `glamour/` and ensure refresh + Drop never touch it!
            let user_file = citadel_fb.join("glamour/keep_me.txt");
            std::fs::write(&user_file, b"user data").unwrap();
            let refreshed = session.refresh_materialized().unwrap().unwrap();
            assert_eq!(refreshed.entry_count, 2);
            assert!(user_file.exists());
        }
        assert!(!citadel_fb.join("glamour/pak01_dir.vpk").exists());
        assert_eq!(
            std::fs::read(citadel_fb.join("glamour/keep_me.txt")).unwrap(),
            b"user data"
        );

        // 3. Clean DirectMaterialized directory removes both pak01_dir.vpk AND empty glamour/ on Drop.
        let citadel_clean = tmp.join("citadel_clean");
        std::fs::create_dir_all(&citadel_clean).unwrap();
        {
            let session =
                WindowsMountSession::mount_direct_fallback(Arc::clone(&bank), &citadel_clean)
                    .unwrap();
            assert_eq!(session.mode(), &WindowsMountMode::DirectMaterialized);
            assert!(citadel_clean.join("glamour/pak01_dir.vpk").exists());
        }
        assert!(!citadel_clean.join("glamour").exists());

        // 4. Existing non-glamour user files prevent symlink replacement and select DirectMaterialized safely.
        let citadel_existing = tmp.join("citadel_existing_user_files");
        std::fs::create_dir_all(citadel_existing.join("glamour")).unwrap();
        std::fs::write(citadel_existing.join("glamour/custom.txt"), b"preserve").unwrap();
        {
            let session = WindowsMountSession::mount_with_connector(
                Arc::clone(&bank),
                &citadel_existing,
                |_, _, _| panic!("connector should not run when user files exist at mountpoint"),
            )
            .unwrap();
            assert_eq!(session.mode(), &WindowsMountMode::DirectMaterialized);
            assert!(citadel_existing.join("glamour/pak01_dir.vpk").exists());
        }
        assert!(!citadel_existing.join("glamour/pak01_dir.vpk").exists());
        assert_eq!(
            std::fs::read(citadel_existing.join("glamour/custom.txt")).unwrap(),
            b"preserve"
        );

        // 5. Simulated LoopbackWebDav success: verifies port/UNC, live HTTP serving, symlink & server teardown on Drop.
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::net::TcpStream;
            let citadel_dav = tmp.join("citadel_dav");
            let fake_unc_backing = tmp.join("fake_unc_target");
            std::fs::create_dir_all(&citadel_dav).unwrap();
            std::fs::create_dir_all(&fake_unc_backing).unwrap();

            // Pre-seed a stale symlink to verify crash-leftover recovery before mount!
            std::os::unix::fs::symlink(&fake_unc_backing, citadel_dav.join("glamour")).unwrap();

            let bound_port: u16;
            {
                let session = WindowsMountSession::mount_with_connector(
                    Arc::clone(&bank),
                    &citadel_dav,
                    |mountpoint, unc_target, expected_len| {
                        assert_eq!(expected_len, bank.dir_vpk_bytes.len() as u64);
                        assert!(unc_target.ends_with(r"\DavWWWRoot\glamour"));
                        std::os::unix::fs::symlink(&fake_unc_backing, mountpoint)
                            .map_err(|e| e.to_string())
                    },
                )
                .unwrap();

                match session.mode() {
                    WindowsMountMode::LoopbackWebDav { port, unc_target } => {
                        bound_port = *port;
                        assert_eq!(
                            unc_target,
                            &format!(r"\\127.0.0.1@{port}\DavWWWRoot\glamour")
                        );
                    }
                    other => panic!("expected LoopbackWebDav, got {other:?}"),
                }

                // Live loopback server serves /glamour/pak01_dir.vpk while session is alive.
                let mut s = TcpStream::connect(("127.0.0.1", bound_port)).unwrap();
                s.write_all(b"HEAD /glamour/pak01_dir.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
                    .unwrap();
                let mut resp = String::new();
                s.read_to_string(&mut resp).unwrap();
                assert!(resp.contains("200 OK"));
                assert!(citadel_dav.join("glamour").symlink_metadata().unwrap().file_type().is_symlink());
            }

            // After Drop: symlink is gone AND loopback WebDAV listener is stopped!
            assert!(std::fs::symlink_metadata(citadel_dav.join("glamour")).is_err());
            assert!(TcpStream::connect(("127.0.0.1", bound_port)).is_err());
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn compact_fallback_with_real_deadlock_mods_omits_unmodded_hero_soundevents() {
        let (Some(stock_path), Some(calico_path), Some(ed_path)) = (
            discover_stock_vpk_path(),
            env_test_vpk_path("GLAMOUR_TEST_SKIN_VPK"),
            env_test_vpk_path("GLAMOUR_TEST_SFX_VPK"),
        ) else {
            return;
        };
        use std::collections::{BTreeMap, HashMap};

        use glamour_vrf::sound_switch::{
            EIGHT_TRACK_SOUNDSTACK_PATH, HeroSoundSlotPlan, build_convar_8track_soundstack,
        };

        use crate::windows_mount::materialize_compact_fallback;

        let stock = Arc::new(VpkArchive::open(stock_path).unwrap());
        let calico_mod = VpkArchive::open(calico_path).unwrap();
        let ed_mod = VpkArchive::open(ed_path).unwrap();

        let calico = HeroRootPaths {
            slug: "nano".into(),
            model_vmdl_c: Some("models/heroes_staging/nano/nano_v2/nano.vmdl_c".into()),
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        let abrams = HeroRootPaths {
            slug: "abrams".into(),
            model_vmdl_c: None,
            hero_soundevents_c: Some("soundevents/hero/abrams.vsndevts_c".into()),
            vo_soundevents_c: None,
        };
        let haze = HeroRootPaths {
            slug: "haze".into(),
            model_vmdl_c: None,
            hero_soundevents_c: Some("soundevents/hero/haze.vsndevts_c".into()),
            vo_soundevents_c: None,
        };

        let patched_8track = build_convar_8track_soundstack(&stock).unwrap();
        let abrams_plan =
            HeroSoundSlotPlan::build_lazy(&stock, "abrams", "soundevents/hero/abrams.vsndevts_c", 2)
                .unwrap();
        let haze_plan =
            HeroSoundSlotPlan::build_lazy(&stock, "haze", "soundevents/hero/haze.vsndevts_c", 2)
                .unwrap();

        let mut static_inline = BTreeMap::new();
        static_inline.insert(
            "panorama/layout/glamour_overlay.xml".to_string(),
            b"<root/>".to_vec(),
        );
        static_inline.insert(EIGHT_TRACK_SOUNDSTACK_PATH.to_string(), patched_8track);
        static_inline.insert(
            abrams_plan.soundevents_path_c.clone(),
            abrams_plan.compiled_soundevents.clone(),
        );
        static_inline.insert(
            haze_plan.soundevents_path_c.clone(),
            haze_plan.compiled_soundevents.clone(),
        );

        let mut extra_fallbacks = HashMap::new();
        extra_fallbacks.insert("abrams".to_string(), abrams_plan.lazy_vanilla_fallback_map(2));
        extra_fallbacks.insert("haze".to_string(), haze_plan.lazy_vanilla_fallback_map(2));

        let bank = Arc::new(
            VirtualVpkBank::build_with_options(
                Arc::clone(&stock),
                &[calico.clone(), abrams, haze],
                &static_inline,
                &extra_fallbacks,
                2,
                false,
            )
            .unwrap(),
        );

        // Activate Calico skin + Abrams SFX; leave Haze completely vanilla!
        let cal_r0 = remap_hero_mod(&stock, &calico_mod, &calico, 0).unwrap();
        bank.set_hero_state("nano", HeroActiveState::from_bundle("calico@r0", 0, &cal_r0))
            .unwrap();
        let (abrams_overrides, _) = abrams_plan.materialize_mod_overrides(0, &ed_mod).unwrap();
        bank.set_hero_state(
            "abrams",
            HeroActiveState::from_files("ed-abrams@r0", 0, abrams_overrides),
        )
        .unwrap();

        let tmp = std::env::temp_dir().join(format!("glamour_compact_real_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let report = materialize_compact_fallback(&bank, &tmp).unwrap();

        assert_eq!(report.active_heroes, 2);
        let vpk = VpkArchive::open(&report.dir_vpk_path).unwrap();

        // Static UI + patched soundstack present.
        assert!(vpk.contains("panorama/layout/glamour_overlay.xml"));
        assert!(vpk.contains(EIGHT_TRACK_SOUNDSTACK_PATH));

        // Active modded Calico model + slotted material present and parseable as VRF.
        let nano_vmdl = vpk
            .read_entry("models/heroes_staging/nano/nano_v2/nano.vmdl_c")
            .unwrap();
        let nano_vrf = VrfResource::parse(&nano_vmdl).unwrap();
        assert!(
            nano_vrf
                .rerl_entries()
                .unwrap()
                .iter()
                .any(|e| e.path.starts_with("models/glamour/nano/r0/mat_"))
        );
        assert!(vpk.contains("models/glamour/nano/r0/mat_00.vmat_c"));

        // Active modded Abrams multi-gen soundevents + audio slots present.
        assert!(vpk.contains("soundevents/hero/abrams.vsndevts_c"));
        assert!(
            vpk.entries
                .keys()
                .any(|k| k.starts_with("sounds/glamour/abrams/r0/sfx_"))
        );

        // Unmodded Haze multi-gen soundevent MUST be omitted so Haze falls through to stock VPK!
        assert!(!vpk.contains("soundevents/hero/haze.vsndevts_c"));
        assert!(
            !vpk.entries
                .keys()
                .any(|k| k.starts_with("sounds/glamour/haze/"))
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn unique_test_dir(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "glamour_vfs_{tag}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub(super) fn build_synthetic_in_memory_vpk(files: &[(&str, &[u8])]) -> VpkArchive {
        use glamour_vrf::vpk::{VPK_INLINE_ARCHIVE, VpkDirSpec, build_vpk_v2_dir, crc32};

        let mut inline = Vec::new();
        let mut specs = Vec::new();
        for &(path, bytes) in files {
            let off = inline.len() as u32;
            inline.extend_from_slice(bytes);
            specs.push(VpkDirSpec {
                path: path.to_string(),
                crc32: crc32(bytes),
                archive_index: VPK_INLINE_ARCHIVE,
                entry_offset: off,
                entry_length: bytes.len() as u32,
            });
        }
        VpkArchive::from_bytes(build_vpk_v2_dir(&specs, &inline).unwrap()).unwrap()
    }

    fn build_synthetic_soundevent_vrf(sound_paths: &[&str]) -> Vec<u8> {
        use glamour_vrf::kv3_ast::{Kv3Document, Kv3Node};
        use glamour_vrf::vrf::{RESOURCE_HEADER_VERSION, VrfBlock};

        let entries: Vec<(String, Kv3Node)> = sound_paths
            .iter()
            .enumerate()
            .map(|(i, p)| (format!("cue_{i}"), Kv3Node::string(*p)))
            .collect();
        let kv3_bytes = Kv3Document {
            format_guid: [0u8; 16],
            comp_method: 0,
            root: Kv3Node::object(entries),
        }
        .serialize(false)
        .unwrap();
        VrfResource {
            header_version: RESOURCE_HEADER_VERSION,
            resource_version: 1,
            blocks: vec![VrfBlock {
                tag: *b"DATA",
                data: kv3_bytes,
            }],
            trailing_data: Vec::new(),
        }
        .serialize()
        .unwrap()
    }

    #[test]
    fn vfs_05_hero_sync_gate_non_extending_deadline_and_token_timeout_race() {
        use std::time::{Duration, Instant};

        let stock = build_synthetic_in_memory_vpk(&[]);
        let hero = HeroRootPaths {
            slug: "nano".into(),
            model_vmdl_c: None,
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        let bank = Arc::new(VirtualVpkBank::build(&stock, &[hero], 2, false).unwrap());

        // 1. Repeated `begin_hero_sync` on an already-active incomplete gate MUST NOT extend deadline.
        let t0 = Instant::now();
        bank.begin_hero_sync("NANO", t0 + Duration::from_millis(60));
        assert!(bank.is_hero_syncing("nano"));
        assert!(bank.is_chunk_syncing(0));
        std::thread::sleep(Duration::from_millis(15));
        // Repeated room_state broadcast trying to push deadline 5s into the future is ignored.
        bank.begin_hero_sync("nano", Instant::now() + Duration::from_secs(5));
        bank.begin_hero_sync("Nano", Instant::now() + Duration::from_secs(10));

        let bytes = bank.read_chunk(0, 0, 16);
        let elapsed = t0.elapsed();
        assert_eq!(bytes.len(), 16);
        assert!(
            elapsed < Duration::from_millis(400),
            "active HeroSyncGate deadline must not be extended by repeated begin_hero_sync (elapsed={elapsed:?})"
        );
        assert!(
            bank.complete_hero_sync("nano"),
            "original timed-out gate must report missed_window=true"
        );
        assert!(!bank.is_chunk_syncing(0));

        // 2. Token race: a waiter timing out on Gate #1 MUST NEVER mark a freshly re-armed Gate #2 as missed_window!
        for _ in 0..12 {
            bank.begin_hero_sync("nano", Instant::now() + Duration::from_millis(20));
            let b_reader = Arc::clone(&bank);
            let reader = std::thread::spawn(move || {
                let _ = b_reader.read_chunk(0, 0, 16);
            });
            std::thread::sleep(Duration::from_millis(18));
            // Complete Gate #1 and immediately re-arm Gate #2 with a generous 5s deadline.
            let _ = bank.complete_hero_sync("nano");
            bank.begin_hero_sync("nano", Instant::now() + Duration::from_secs(5));
            reader.join().unwrap();
            // Gate #2 has NOT expired, so completing it must report missed_window=false!
            assert!(
                !bank.complete_hero_sync("nano"),
                "late timeout from prior sync gate must not clobber newly re-armed gate's missed_window"
            );
        }
    }

    #[test]
    fn vfs_02_read_slot_exact_bytes_bypasses_read_log_and_sync_gate() {
        use std::collections::{BTreeMap, HashMap};
        use std::time::{Duration, Instant};

        use crate::windows_mount::materialize_compact_fallback;

        let stock_sfx = b"STOCK_VANILLA_SFX_BYTES_EXACT_1234567890".to_vec();
        let stock = build_synthetic_in_memory_vpk(&[("sounds/hero/nano/cast.vsnd_c", &stock_sfx)]);
        let nano = HeroRootPaths {
            slug: "nano".into(),
            model_vmdl_c: None,
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        let mut extra_fallbacks = HashMap::new();
        let mut nano_fb = HashMap::new();
        nano_fb.insert(
            "sounds/glamour/nano/r0/sfx_sm_001.vsnd_c".to_string(),
            "sounds/hero/nano/cast.vsnd_c".to_string(),
        );
        extra_fallbacks.insert("nano".to_string(), nano_fb);

        let bank = Arc::new(
            VirtualVpkBank::build_with_options(
                Arc::new(stock),
                &[nano],
                &BTreeMap::new(),
                &extra_fallbacks,
                2,
                false,
            )
            .unwrap(),
        );

        let mod_sfx = b"MODDED_EXACT_SFX_BYTES".to_vec();
        let mut active = BTreeMap::new();
        active.insert(
            "sounds/glamour/nano/r0/sfx_sm_000.vsnd_c".to_string(),
            mod_sfx.clone(),
        );
        bank.set_hero_state("nano", HeroActiveState::from_files("mod@r0", 0, active))
            .unwrap();

        // Arm a 5-second HeroSyncGate on nano!
        bank.begin_hero_sync("nano", Instant::now() + Duration::from_secs(5));

        let t0 = Instant::now();
        let got_active = bank
            .read_slot_exact_bytes(0, "sounds/glamour/nano/r0/sfx_sm_000.vsnd_c")
            .unwrap();
        let got_vanilla = bank
            .read_slot_exact_bytes(0, "sounds/glamour/nano/r0/sfx_sm_001.vsnd_c")
            .unwrap();
        let got_empty = bank.read_slot_exact_bytes(0, "sounds/glamour/nano/r0/sfx_sm_002.vsnd_c");
        let got_oob = bank.read_slot_exact_bytes(99, "sounds/glamour/nano/r0/sfx_sm_000.vsnd_c");

        let out_dir = unique_test_dir("vfs02_compact");
        let report = materialize_compact_fallback(&bank, &out_dir).unwrap();
        let elapsed = t0.elapsed();

        assert!(
            elapsed < Duration::from_millis(500),
            "read_slot_exact_bytes & materialize_compact_fallback must not block on HeroSyncGate (elapsed={elapsed:?})"
        );
        assert_eq!(got_active.as_slice(), mod_sfx.as_slice());
        assert_eq!(got_vanilla.as_slice(), stock_sfx.as_slice());
        assert!(got_empty.is_none());
        assert!(got_oob.is_none());
        assert!(
            bank.recent_reads(64).is_empty(),
            "read_slot_exact_bytes must not pollute read_log"
        );

        let compact = VpkArchive::open(&report.dir_vpk_path).unwrap();
        assert_eq!(
            compact
                .read_entry("sounds/glamour/nano/r0/sfx_sm_000.vsnd_c")
                .unwrap(),
            mod_sfx
        );
        assert_eq!(
            compact
                .read_entry("sounds/glamour/nano/r0/sfx_sm_001.vsnd_c")
                .unwrap(),
            stock_sfx
        );

        bank.clear_all_sync_gates();
        let _ = std::fs::remove_dir_all(&out_dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn vfs_03_04_11_fuse_edge_cases_statfs_and_nonblocking_sync_gate() {
        use std::ffi::CString;
        use std::time::{Duration, Instant};

        use crate::fuse_fs::{DIR_VPK_INO, ROOT_INO};

        let stock = build_synthetic_in_memory_vpk(&[]);
        let heroes = vec![
            HeroRootPaths {
                slug: "nano".into(),
                model_vmdl_c: None,
                hero_soundevents_c: None,
                vo_soundevents_c: None,
            },
            HeroRootPaths {
                slug: "abrams".into(),
                model_vmdl_c: None,
                hero_soundevents_c: None,
                vo_soundevents_c: None,
            },
        ];
        let bank = Arc::new(VirtualVpkBank::build(&stock, &heroes, 2, false).unwrap());

        // Unit checks for FUSE edge-case invariants (always run even without /dev/fuse).
        let fs = GlamourFuseFs::new(Arc::clone(&bank));
        assert!(
            fs.attr_for_ino(0).is_none(),
            "ino == 0 must return None instead of underflowing"
        );
        assert_eq!(fs.check_open_ino(ROOT_INO), Err(libc::EISDIR));
        assert_eq!(fs.check_open_ino(DIR_VPK_INO), Ok(()));
        assert_eq!(fs.check_open_ino(0), Err(libc::ENOENT));
        assert_eq!(fs.check_readdir_args(ROOT_INO, -1), Err(libc::EINVAL));
        assert_eq!(fs.check_readdir_args(DIR_VPK_INO, 0), Err(libc::ENOTDIR));
        assert_eq!(fs.check_readdir_args(ROOT_INO, 0), Ok(0));
        assert!(fs.dir_vpk_read_slice(u64::MAX, u32::MAX as usize).is_empty());

        // Live FUSE3 checks when /dev/fuse is accessible.
        if !Path::new("/dev/fuse").exists() {
            return;
        }
        let mountpoint = unique_test_dir("vfs03_fuse");
        let session = match GlamourFuseFs::spawn_mount(Arc::clone(&bank), &mountpoint) {
            Ok(s) => s,
            Err(_) => {
                let _ = std::fs::remove_dir_all(&mountpoint);
                return;
            }
        };

        // 1. statfs returns sensible non-zero filesystem stats (for Wine/Proton GetDiskFreeSpaceExW).
        let c_mp = CString::new(mountpoint.to_str().unwrap()).unwrap();
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::statvfs(c_mp.as_ptr(), &mut st) };
        assert_eq!(rc, 0, "statvfs on FUSE3 mount failed");
        assert!(st.f_blocks > 0);
        assert_eq!(st.f_bsize, 4096);
        assert_eq!(st.f_namemax, 255);

        // 2. Spawning a second mount on the same live mountpoint is rejected instead of hijacking it.
        assert!(
            GlamourFuseFs::spawn_mount(Arc::clone(&bank), &mountpoint).is_err(),
            "active live FUSE mount must not be blindly unmounted by a second spawn_mount"
        );

        // 3. Non-blocking HeroSyncGate: holding a 2s sync gate on hero 0 (pak01_001.vpk) MUST NOT
        //    stall reads of pak01_dir.vpk, hero 1 (pak01_002.vpk), metadata, or readdir!
        let mut abrams_files = std::collections::BTreeMap::new();
        let abrams_payload = b"ABRAMS_NONBLOCKING_READ_PAYLOAD".to_vec();
        abrams_files.insert(
            "models/glamour/abrams/r0/mat_00.vmat_c".to_string(),
            abrams_payload.clone(),
        );
        bank.set_hero_state(
            "abrams",
            HeroActiveState::from_files("abrams@r0", 0, abrams_files),
        )
        .unwrap();

        bank.begin_hero_sync("nano", Instant::now() + Duration::from_secs(2));
        let nano_path = mountpoint.join("pak01_001.vpk");
        let blocked_reader = std::thread::spawn(move || {
            let mut f = File::open(&nano_path).unwrap();
            let mut buf = [0u8; 32];
            f.read_exact(&mut buf).unwrap();
            buf
        });

        // Give the background thread time to enter the FUSE read handler on pak01_001.vpk.
        std::thread::sleep(Duration::from_millis(40));

        let t_probe = Instant::now();
        let dir_bytes = std::fs::read(mountpoint.join("pak01_dir.vpk")).unwrap();
        assert_eq!(dir_bytes.as_slice(), bank.dir_vpk_bytes.as_slice());

        let mut abrams_f = File::open(mountpoint.join("pak01_002.vpk")).unwrap();
        let mut abrams_buf = vec![0u8; abrams_payload.len()];
        abrams_f.read_exact(&mut abrams_buf).unwrap();
        assert_eq!(abrams_buf, abrams_payload);

        let entries: Vec<String> = std::fs::read_dir(&mountpoint)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(entries.contains(&"pak01_dir.vpk".to_string()));
        assert!(entries.contains(&"pak01_001.vpk".to_string()));
        assert!(entries.contains(&"pak01_002.vpk".to_string()));

        assert!(
            t_probe.elapsed() < Duration::from_millis(400),
            "pak01_dir.vpk / other hero / readdir stalled while nano HeroSyncGate was armed ({:?})",
            t_probe.elapsed()
        );

        // Release nano's sync gate and verify the blocked worker finishes immediately.
        let t_release = Instant::now();
        assert!(!bank.complete_hero_sync("nano"));
        let _nano_bytes = blocked_reader.join().unwrap();
        assert!(
            t_release.elapsed() < Duration::from_millis(500),
            "blocked FUSE worker did not wake promptly on complete_hero_sync"
        );

        drop(abrams_f);
        drop(session);
        let _ = std::fs::remove_dir_all(&mountpoint);
    }

    #[test]
    fn vfs_06_09_subsystems_vo_only_sfx_r2_visual_update_normalization_oob_and_lru_cache() {
        use std::collections::{BTreeMap, HashMap};

        use crate::windows_mount::materialize_compact_fallback;

        let stock_sfx_a = vec![0xAAu8; 90];
        let stock_sfx_b = vec![0xBBu8; 90];
        let stock_sfx_c = vec![0xCCu8; 90];
        let stock_vo_a = vec![0xDDu8; 64];
        let stock_model = vec![0x11u8; 128];
        let stock = build_synthetic_in_memory_vpk(&[
            ("models/heroes/nano/nano.vmdl_c", &stock_model),
            ("sounds/hero/nano/a.vsnd_c", &stock_sfx_a),
            ("sounds/hero/nano/b.vsnd_c", &stock_sfx_b),
            ("sounds/hero/nano/c.vsnd_c", &stock_sfx_c),
            ("sounds/vo/abrams/line0.vsnd_c", &stock_vo_a),
        ]);

        let nano_sfx_se = build_synthetic_soundevent_vrf(&[
            "sounds/glamour/nano/r0/sfx_sm_000.vsnd",
            "sounds/glamour/nano/r2/sfx_sm_000.vsnd",
        ]);
        let nano_vo_se =
            build_synthetic_soundevent_vrf(&["sounds/glamour/nano/r0/vo_sm_000.vsnd"]);
        let abrams_sfx_se =
            build_synthetic_soundevent_vrf(&["sounds/glamour/abrams/r0/sfx_sm_000.vsnd"]);
        let abrams_vo_se =
            build_synthetic_soundevent_vrf(&["sounds/glamour/abrams/r0/vo_sm_000.vsnd"]);
        let haze_sfx_se =
            build_synthetic_soundevent_vrf(&["sounds/glamour/haze/r0/sfx_sm_000.vsnd"]);

        let mut static_inline = BTreeMap::new();
        static_inline.insert("panorama/layout/glamour.xml".to_string(), b"<root/>".to_vec());
        static_inline.insert("soundevents/hero/nano.vsndevts_c".to_string(), nano_sfx_se);
        static_inline.insert(
            "soundevents/vo/generated_vo_hero_nano.vsndevts_c".to_string(),
            nano_vo_se,
        );
        static_inline.insert("soundevents/hero/abrams.vsndevts_c".to_string(), abrams_sfx_se);
        static_inline.insert(
            "soundevents/vo/generated_vo_hero_abrams.vsndevts_c".to_string(),
            abrams_vo_se,
        );
        static_inline.insert("soundevents/hero/haze.vsndevts_c".to_string(), haze_sfx_se);

        let heroes = vec![
            HeroRootPaths {
                slug: "Nano".into(), // mixed case to test slug normalization
                model_vmdl_c: Some("models/heroes/nano/nano.vmdl_c".into()),
                hero_soundevents_c: Some("soundevents/hero/nano.vsndevts_c".into()),
                vo_soundevents_c: Some("soundevents/vo/generated_vo_hero_nano.vsndevts_c".into()),
            },
            HeroRootPaths {
                slug: "abrams".into(),
                model_vmdl_c: None,
                hero_soundevents_c: Some("soundevents/hero/abrams.vsndevts_c".into()),
                vo_soundevents_c: Some("soundevents/vo/generated_vo_hero_abrams.vsndevts_c".into()),
            },
            HeroRootPaths {
                slug: "haze".into(),
                model_vmdl_c: None,
                hero_soundevents_c: Some("soundevents/hero/haze.vsndevts_c".into()),
                vo_soundevents_c: None,
            },
        ];

        // Duplicate normalized hero slugs must be rejected cleanly.
        let dup_heroes = vec![
            HeroRootPaths {
                slug: "Nano".into(),
                model_vmdl_c: None,
                hero_soundevents_c: None,
                vo_soundevents_c: None,
            },
            HeroRootPaths {
                slug: "nano".into(),
                model_vmdl_c: None,
                hero_soundevents_c: None,
                vo_soundevents_c: None,
            },
        ];
        assert!(VirtualVpkBank::build(&stock, &dup_heroes, 2, false).is_err());

        // Duplicate normalized static_inline_files must be rejected cleanly.
        let mut dup_static = BTreeMap::new();
        dup_static.insert("Panorama/UI.xml".to_string(), b"a".to_vec());
        dup_static.insert("panorama\\ui.xml".to_string(), b"b".to_vec());
        assert!(VirtualVpkBank::build_with_static(&stock, &heroes, &dup_static, 2, false).is_err());

        // Static inline colliding with model_vmdl_c must not fail build_vpk_v2_dir.
        let mut static_with_model = BTreeMap::new();
        static_with_model.insert(
            "Models\\Heroes\\Nano\\Nano.vmdl_c".to_string(),
            b"static_model".to_vec(),
        );
        assert!(
            VirtualVpkBank::build_with_static(&stock, &heroes, &static_with_model, 2, false)
                .is_ok()
        );

        let mut extra_fallbacks = HashMap::new();
        let mut nano_fb = HashMap::new();
        for g in 0..4u8 {
            nano_fb.insert(
                format!("sounds/glamour/nano/r{g}/sfx_sm_001.vsnd_c"),
                "sounds/hero/nano/a.vsnd_c".to_string(),
            );
        }
        nano_fb.insert(
            "sounds/glamour/nano/r0/sfx_sm_002.vsnd_c".to_string(),
            "sounds/hero/nano/b.vsnd_c".to_string(),
        );
        nano_fb.insert(
            "sounds/glamour/nano/r0/sfx_sm_003.vsnd_c".to_string(),
            "sounds/hero/nano/c.vsnd_c".to_string(),
        );
        extra_fallbacks.insert("NANO".to_string(), nano_fb);

        let mut abrams_fb = HashMap::new();
        abrams_fb.insert(
            "sounds/glamour/abrams/r0/vo_sm_001.vsnd_c".to_string(),
            "sounds/vo/abrams/line0.vsnd_c".to_string(),
        );
        extra_fallbacks.insert("abrams".to_string(), abrams_fb);

        let bank = Arc::new(
            VirtualVpkBank::build_with_options(
                Arc::new(stock),
                &heroes,
                &static_inline,
                &extra_fallbacks,
                4,
                false,
            )
            .unwrap(),
        );

        // OOB chunk_idx must return empty Vec instead of panicking.
        assert!(bank.read_chunk(999, 0, 64).is_empty());

        // Verify .vmesh_c slot tier from glamour-vrf/remap.rs is present in layout!
        assert!(
            bank.chunks[0]
                .slots
                .iter()
                .any(|s| s.path == "models/glamour/nano/r0/mesh_00.vmesh_c")
        );

        // Mount Nano: skin@r0 (with .vmesh_c) + VO@r0 + SFX@r0.
        let mut nano_init = BTreeMap::new();
        nano_init.insert("models/glamour/nano/r0/mesh_00.vmesh_c".into(), b"MESH_R0".to_vec());
        nano_init.insert("models/glamour/nano/r0/mat_00.vmat_c".into(), b"MAT_R0".to_vec());
        nano_init.insert("sounds/glamour/nano/r0/sfx_sm_000.vsnd_c".into(), b"SFX_R0".to_vec());
        nano_init.insert("sounds/glamour/nano/r0/vo_sm_000.vsnd_c".into(), b"VO_R0".to_vec());
        bank.set_hero_state("NANO", HeroActiveState::from_files("nano-all@r0", 0, nano_init))
            .unwrap();

        // Rotate SFX r0 -> r2 via replace_hero_audio_gen (SFX-only):
        // - Must prune stale r0/sfx_sm_000.vsnd_c (no RAM leak)
        // - Must preserve visuals (mesh_00, mat_00) and model_gen=0
        // - Must preserve active VO (r0/vo_sm_000.vsnd_c) and vo_gen=0!
        let mut nano_sfx_r2 = BTreeMap::new();
        nano_sfx_r2.insert("sounds/glamour/nano/r2/sfx_sm_000.vsnd_c".into(), b"SFX_R2".to_vec());
        bank.replace_hero_audio_gen("Nano", "nano-sfx@r2", 2, nano_sfx_r2)
            .unwrap();

        assert!(
            !bank.has_active_file("nano", "sounds/glamour/nano/r0/sfx_sm_000.vsnd_c"),
            "stale r0 SFX must be pruned on rotation to r2"
        );
        assert!(bank.has_active_file("nano", "sounds/glamour/nano/r2/sfx_sm_000.vsnd_c"));
        assert!(bank.has_active_file("nano", "models/glamour/nano/r0/mesh_00.vmesh_c"));
        assert!(
            bank.has_active_file("nano", "sounds/glamour/nano/r0/vo_sm_000.vsnd_c"),
            "replace_hero_audio_gen must not wipe VO when no VO files were supplied"
        );
        let st_nano = bank.active_hero_state("nano").unwrap();
        assert_eq!(st_nano.model_gen, 0);
        assert_eq!(st_nano.sfx_gen, 2);
        assert_eq!(st_nano.vo_gen, 0);

        // Full audio-layer swap via replace_hero_audio_layer (SFX-only replacing VO+SFX):
        // - Must clear stale VO (r0/vo_sm_000.vsnd_c) so VO does not bleed into SFX-only mod
        // - Must still preserve visuals (mesh_00, mat_00) and model_gen=0!
        let mut nano_sfx_r3 = BTreeMap::new();
        nano_sfx_r3.insert(
            "sounds/glamour/nano/r3/sfx_sm_000.vsnd_c".into(),
            b"SFX_R3".to_vec(),
        );
        bank.replace_hero_audio_layer("Nano", "nano-sfx@r3", 3, nano_sfx_r3)
            .unwrap();
        assert!(
            !bank.has_active_file("nano", "sounds/glamour/nano/r0/vo_sm_000.vsnd_c"),
            "replace_hero_audio_layer must clear stale VO when swapping to an SFX-only audio mod"
        );
        assert!(bank.has_active_file("nano", "sounds/glamour/nano/r3/sfx_sm_000.vsnd_c"));
        assert!(bank.has_active_file("nano", "models/glamour/nano/r0/mesh_00.vmesh_c"));
        assert!(bank.has_active_file("nano", "models/glamour/nano/r0/mat_00.vmat_c"));

        // Restore Nano VO + SFX@r2 for the subsequent merge/compact assertions below.
        let mut nano_restore = BTreeMap::new();
        nano_restore.insert("models/glamour/nano/r0/mesh_00.vmesh_c".into(), b"MESH_R0".to_vec());
        nano_restore.insert("models/glamour/nano/r0/mat_00.vmat_c".into(), b"MAT_R0".to_vec());
        nano_restore.insert("sounds/glamour/nano/r2/sfx_sm_000.vsnd_c".into(), b"SFX_R2".to_vec());
        nano_restore.insert("sounds/glamour/nano/r0/vo_sm_000.vsnd_c".into(), b"VO_R0".to_vec());
        bank.set_hero_state("nano", HeroActiveState::from_files("nano-restored", 2, nano_restore))
            .unwrap();

        // Startup probe read-state clearing must remove probe-induced visual/audio read flags & logs.
        let _ = bank.read_chunk(0, 0, 64);
        assert!(!bank.recent_reads(16).is_empty());
        bank.clear_probe_read_state();
        assert!(!bank.was_hero_visual_read("nano"));
        assert!(!bank.was_hero_audio_read("nano"));
        assert!(bank.recent_reads(16).is_empty());

        // Update Nano visuals to r1 via merge_hero_files: MUST NOT clobber sfx_gen=2!
        let mut nano_vis_r1 = BTreeMap::new();
        nano_vis_r1.insert("models/glamour/nano/r1/mat_00.vmat_c".into(), b"MAT_R1".to_vec());
        bank.merge_hero_files("nano", "nano-vis@r1", 1, nano_vis_r1)
            .unwrap();
        let st_nano_after_vis = bank.active_hero_state("nano").unwrap();
        assert_eq!(st_nano_after_vis.model_gen, 1);
        assert_eq!(st_nano_after_vis.sfx_gen, 2);
        assert_eq!(st_nano_after_vis.vo_gen, 0);

        // Mount Abrams as VO-only @ r0!
        let mut abrams_vo = BTreeMap::new();
        abrams_vo.insert(
            "sounds/glamour/abrams/r0/vo_sm_000.vsnd_c".into(),
            b"ABRAMS_VO_MOD".to_vec(),
        );
        bank.set_hero_state("abrams", HeroActiveState::from_files("abrams-vo@r0", 0, abrams_vo))
            .unwrap();

        // Materialize compact fallback and inspect every file!
        let out_dir = unique_test_dir("vfs06_compact");
        let report = materialize_compact_fallback(&bank, &out_dir).unwrap();
        let vpk = VpkArchive::open(&report.dir_vpk_path).unwrap();

        // Nano: SFX soundevent kept even though visual update changed model_gen/generation to 1!
        assert!(vpk.contains("soundevents/hero/nano.vsndevts_c"));
        assert!(vpk.contains("soundevents/vo/generated_vo_hero_nano.vsndevts_c"));
        assert_eq!(
            vpk.read_entry("sounds/glamour/nano/r2/sfx_sm_000.vsnd_c").unwrap(),
            b"SFX_R2"
        );
        // Vanilla SFX fallback cues packed for BOTH r0 (initial ConVar) AND r2 (sfx_gen), NOT r1/r3!
        assert_eq!(
            vpk.read_entry("sounds/glamour/nano/r0/sfx_sm_001.vsnd_c").unwrap(),
            stock_sfx_a
        );
        assert_eq!(
            vpk.read_entry("sounds/glamour/nano/r2/sfx_sm_001.vsnd_c").unwrap(),
            stock_sfx_a
        );
        assert!(!vpk.contains("sounds/glamour/nano/r1/sfx_sm_001.vsnd_c"));
        assert!(!vpk.contains("sounds/glamour/nano/r3/sfx_sm_001.vsnd_c"));

        // Abrams (VO-only): VO soundevent + VO mod + VO fallback kept; unmodded SFX soundevent omitted!
        assert!(vpk.contains("soundevents/vo/generated_vo_hero_abrams.vsndevts_c"));
        assert_eq!(
            vpk.read_entry("sounds/glamour/abrams/r0/vo_sm_000.vsnd_c").unwrap(),
            b"ABRAMS_VO_MOD"
        );
        assert_eq!(
            vpk.read_entry("sounds/glamour/abrams/r0/vo_sm_001.vsnd_c").unwrap(),
            stock_vo_a
        );
        assert!(
            !vpk.contains("soundevents/hero/abrams.vsndevts_c"),
            "VO-only hero must omit unmodded ability SFX soundevent so stock SFX plays"
        );

        // Haze (vanilla): omitted cleanly!
        assert!(!vpk.contains("soundevents/hero/haze.vsndevts_c"));

        // Test byte-bounded LRU vanilla_cache: budget 200 bytes for three 90-byte stock sounds.
        bank.set_vanilla_cache_budget(200, 64);
        assert_eq!(
            bank.read_slot_exact_bytes(0, "sounds/glamour/nano/r0/sfx_sm_001.vsnd_c")
                .unwrap()
                .as_slice(),
            stock_sfx_a.as_slice()
        );
        assert_eq!(
            bank.read_slot_exact_bytes(0, "sounds/glamour/nano/r0/sfx_sm_002.vsnd_c")
                .unwrap()
                .as_slice(),
            stock_sfx_b.as_slice()
        );
        assert_eq!(bank.vanilla_cache_stats(), (2, 180));
        // Touch A again so B becomes least-recently-used.
        let _ = bank.read_slot_exact_bytes(0, "sounds/glamour/nano/r0/sfx_sm_001.vsnd_c");
        // Reading C (90B) exceeds 200B budget -> evicts 1 entry (B), keeping 2 entries (180B <= 200B)!
        assert_eq!(
            bank.read_slot_exact_bytes(0, "sounds/glamour/nano/r0/sfx_sm_003.vsnd_c")
                .unwrap()
                .as_slice(),
            stock_sfx_c.as_slice()
        );
        let (cnt, bytes) = bank.vanilla_cache_stats();
        assert_eq!(cnt, 2, "LRU must evict oldest entry instead of clearing entire cache");
        assert!(bytes <= 200, "vanilla cache bytes ({bytes}) exceeded budget 200");

        let _ = std::fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn vfs_01_12_windows_mount_chunk_probe_reg_parser_refresh_and_locked_classification() {
        use std::collections::BTreeMap;

        use crate::windows_mount::{
            PrepareOutcome, WindowsMountMode, WindowsMountSession, parse_reg_dword_value,
            prepare_mountpoint_for_mount, probe_dir_and_chunk_read,
        };

        // 1. Registry FileSizeLimitInBytes parsing.
        let reg_out = "\r\nHKEY_LOCAL_MACHINE\\SYSTEM\\CurrentControlSet\\Services\\WebClient\\Parameters\r\n    FileSizeLimitInBytes    REG_DWORD    0x2faf080\r\n";
        assert_eq!(
            parse_reg_dword_value(reg_out, "FileSizeLimitInBytes"),
            Some(50_000_000)
        );
        assert_eq!(parse_reg_dword_value(reg_out, "OtherKey"), None);

        // 2. Direct chunk probe checks pak01_dir.vpk AND opens+reads 64 bytes of pak01_001.vpk.
        let probe_dir = unique_test_dir("vfs01_probe");
        std::fs::write(probe_dir.join("pak01_dir.vpk"), vec![1u8; 128]).unwrap();
        // Missing chunk fails with diagnostic error.
        let err_missing =
            probe_dir_and_chunk_read(&probe_dir, 128, Some(("pak01_001.vpk", 256))).unwrap_err();
        assert!(err_missing.contains("pak01_001.vpk"));
        // Wrong chunk size fails.
        std::fs::write(probe_dir.join("pak01_001.vpk"), vec![2u8; 100]).unwrap();
        let err_size =
            probe_dir_and_chunk_read(&probe_dir, 128, Some(("pak01_001.vpk", 256))).unwrap_err();
        assert!(err_size.contains("size mismatch"));
        // Valid chunk passes 64-byte read probe.
        std::fs::write(probe_dir.join("pak01_001.vpk"), vec![2u8; 256]).unwrap();
        assert!(probe_dir_and_chunk_read(&probe_dir, 128, Some(("pak01_001.vpk", 256))).is_ok());

        // 3. mount_with_probe_connector passes chunk info & falls back cleanly on chunk failure.
        let stock = build_synthetic_in_memory_vpk(&[]);
        let hero = HeroRootPaths {
            slug: "nano".into(),
            model_vmdl_c: None,
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        let bank = Arc::new(VirtualVpkBank::build(&stock, &[hero], 2, false).unwrap());
        let citadel = unique_test_dir("vfs01_citadel");

        let mut session = WindowsMountSession::mount_with_probe_connector(
            Arc::clone(&bank),
            &citadel,
            |_mp, _unc, dir_len, chunk_probe| {
                assert_eq!(dir_len, bank.dir_vpk_bytes.len() as u64);
                let (cname, csize) = chunk_probe.expect("chunk probe must be passed");
                assert_eq!(cname, "pak01_001.vpk");
                assert_eq!(csize, bank.chunks[0].total_size);
                Err("WebClient FileSizeLimitInBytes rejected pak01_001.vpk".into())
            },
        )
        .unwrap();
        assert_eq!(session.mode(), &WindowsMountMode::DirectMaterialized);
        assert!(
            session
                .fallback_reason()
                .unwrap()
                .contains("FileSizeLimitInBytes")
        );

        // Repeated refresh_materialized updates disk atomically with no leftover temp files!
        for iter in 0..3u8 {
            let mut files = BTreeMap::new();
            let payload = format!("LIVE_REFRESH_PAYLOAD_{iter}").into_bytes();
            files.insert("models/glamour/nano/r0/mat_00.vmat_c".into(), payload.clone());
            bank.set_hero_state("nano", HeroActiveState::from_files("swap", 0, files))
                .unwrap();
            let rep = session.refresh_materialized().unwrap().unwrap();
            let vpk = VpkArchive::open(&rep.dir_vpk_path).unwrap();
            assert_eq!(
                vpk.read_entry("models/glamour/nano/r0/mat_00.vmat_c").unwrap(),
                payload
            );
            // Verify zero stray .tmp.* files remain.
            let tmp_leftovers: Vec<_> = std::fs::read_dir(session.mountpoint())
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
                .collect();
            assert!(tmp_leftovers.is_empty());
        }
        drop(session);

        // 4. prepare_mountpoint_for_mount cleans unique temp files (`pak01_dir.vpk.tmp.<pid>.<seq>`).
        let mp_tmp_clean = citadel.join("glamour_tmp_cleanup");
        std::fs::create_dir_all(&mp_tmp_clean).unwrap();
        std::fs::write(mp_tmp_clean.join("pak01_dir.vpk.tmp.99999.7"), b"stale").unwrap();
        assert_eq!(
            prepare_mountpoint_for_mount(&mp_tmp_clean).unwrap(),
            PrepareOutcome::Clean
        );
        assert!(!mp_tmp_clean.exists());

        // 5. Locked/unremovable pak01_dir.vpk must NOT be misclassified as ExistingUserFiles!
        #[cfg(unix)]
        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt;
            let mp_locked = citadel.join("glamour_locked");
            std::fs::create_dir_all(&mp_locked).unwrap();
            std::fs::write(mp_locked.join("pak01_dir.vpk"), b"locked").unwrap();
            std::fs::set_permissions(&mp_locked, std::fs::Permissions::from_mode(0o555)).unwrap();
            let outcome = prepare_mountpoint_for_mount(&mp_locked).unwrap();
            std::fs::set_permissions(&mp_locked, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(
                matches!(outcome, PrepareOutcome::LockedGlamourFiles(_)),
                "locked pak01_dir.vpk must be classified as LockedGlamourFiles, got {outcome:?}"
            );
        }

        let _ = std::fs::remove_dir_all(&probe_dir);
        let _ = std::fs::remove_dir_all(&citadel);
    }

    #[test]
    fn vfs_07_10_webdav_hardening_limits_100_continue_dynamic_etag_range_and_percent_decoding() {
        use std::collections::BTreeMap;
        use std::io::Write;
        use std::net::TcpStream;

        use crate::webdav::{format_http_date, format_iso8601_utc, spawn_loopback_webdav};

        // Date formatting exact vectors.
        assert_eq!(format_http_date(0), "Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(format_http_date(1_700_000_000), "Tue, 14 Nov 2023 22:13:20 GMT");
        assert_eq!(format_iso8601_utc(1_709_164_800), "2024-02-29T00:00:00Z");

        let stock = build_synthetic_in_memory_vpk(&[]);
        let hero = HeroRootPaths {
            slug: "nano".into(),
            model_vmdl_c: None,
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        let bank = Arc::new(VirtualVpkBank::build(&stock, &[hero], 2, false).unwrap());
        let dav = spawn_loopback_webdav(Arc::clone(&bank), 0).unwrap();

        let http_req = |req: &str| -> (String, Vec<u8>) {
            let mut s = TcpStream::connect(dav.addr).unwrap();
            s.write_all(req.as_bytes()).unwrap();
            let mut resp = Vec::new();
            s.read_to_end(&mut resp).unwrap();
            let split = resp.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
            (
                String::from_utf8(resp[..split].to_vec()).unwrap(),
                resp[split + 4..].to_vec(),
            )
        };
        let extract_header = |hdrs: &str, name: &str| -> Option<String> {
            let needle = format!("{}:", name.to_ascii_lowercase());
            hdrs.lines().find_map(|l| {
                if l.to_ascii_lowercase().starts_with(&needle) {
                    Some(l[needle.len()..].trim().to_string())
                } else {
                    None
                }
            })
        };

        // 1. Oversized request line (> 8 KiB) -> 414 URI Too Long.
        let huge_path = "a".repeat(9000);
        let (st_414, _) = http_req(&format!("GET /{huge_path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"));
        assert!(st_414.contains("414 URI Too Long"), "got: {st_414}");

        // 2. Oversized header line (> 8 KiB) -> 431.
        let huge_val = "x".repeat(9000);
        let (st_431a, _) = http_req(&format!(
            "GET /glamour/pak01_dir.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Big: {huge_val}\r\n\r\n"
        ));
        assert!(st_431a.contains("431 Request Header Fields Too Large"));

        // 3. Too many headers (> 64) -> 431.
        let mut many_hdrs = String::from("GET /glamour/pak01_dir.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\n");
        for i in 0..70 {
            many_hdrs.push_str(&format!("X-H{i}: v\r\n"));
        }
        many_hdrs.push_str("\r\n");
        let (st_431b, _) = http_req(&many_hdrs);
        assert!(st_431b.contains("431 Request Header Fields Too Large"));

        // 4. Oversized Content-Length (> 64 KiB) -> 413 Payload Too Large.
        let (st_413, _) = http_req(
            "PROPFIND /glamour/ HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 999999\r\n\r\n",
        );
        assert!(st_413.contains("413 Payload Too Large"));

        // 5. Expect: 100-continue sends `HTTP/1.1 100 Continue` BEFORE receiving request body!
        {
            let body = "<?xml version=\"1.0\"?><D:propfind xmlns:D=\"DAV:\"><D:allprop/></D:propfind>";
            let mut s = TcpStream::connect(dav.addr).unwrap();
            s.set_read_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
            write!(
                s,
                "PROPFIND /glamour/ HTTP/1.1\r\nHost: 127.0.0.1\r\nDepth: 1\r\nExpect: 100-continue\r\nContent-Length: {}\r\n\r\n",
                body.len()
            )
            .unwrap();
            s.flush().unwrap();
            let mut interim = [0u8; 25];
            s.read_exact(&mut interim).unwrap();
            assert_eq!(&interim, b"HTTP/1.1 100 Continue\r\n\r\n");
            s.write_all(body.as_bytes()).unwrap();
            s.flush().unwrap();
            let mut rest = String::new();
            s.read_to_string(&mut rest).unwrap();
            assert!(rest.contains("207 Multi-Status"));
            assert!(rest.contains("<D:getetag>"));
            assert!(!rest.contains("1970"));
        }

        // 6. Dynamic ETag and Last-Modified bump across hero swap (never 1970!).
        let (h1, _) = http_req("HEAD /glamour/pak01_001.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        let etag1 = extract_header(&h1, "ETag").expect("ETag header missing");
        let lm1 = extract_header(&h1, "Last-Modified").expect("Last-Modified header missing");
        assert!(extract_header(&h1, "Date").is_some());
        assert!(!lm1.contains("1970"));

        let mut mod_files = BTreeMap::new();
        mod_files.insert("models/glamour/nano/r0/mat_00.vmat_c".into(), b"SWAP_BYTES_01234567".to_vec());
        bank.set_hero_state("nano", HeroActiveState::from_files("swap@r0", 0, mod_files))
            .unwrap();

        let (h2, _) = http_req("HEAD /glamour/pak01_001.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        let etag2 = extract_header(&h2, "ETag").unwrap();
        let lm2 = extract_header(&h2, "Last-Modified").unwrap();
        assert_ne!(etag1, etag2, "ETag must change after hero swap");
        assert_ne!(lm1, lm2, "Last-Modified must advance after hero swap");

        let (pf_hdr, pf_body) = http_req(
            "PROPFIND /glamour/pak01_001.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\nDepth: 0\r\n\r\n",
        );
        let pf_xml = String::from_utf8(pf_body).unwrap();
        assert!(pf_hdr.contains("207 Multi-Status"));
        assert!(pf_xml.contains(&format!("<D:getlastmodified>{lm2}</D:getlastmodified>")));
        assert!(pf_xml.contains("<D:getetag>&quot;glamour-c001-v2&quot;</D:getetag>"));

        // 7. Case-insensitive Range & Multi-range -> 200 OK per RFC 9110.
        let (ci_hdr, ci_body) = http_req(
            "GET /glamour/pak01_dir.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: BYTES=0-7\r\n\r\n",
        );
        assert!(ci_hdr.contains("206 Partial Content"));
        assert_eq!(ci_body.as_slice(), &bank.dir_vpk_bytes[..8]);

        let (mr_hdr, mr_body) = http_req(
            "GET /glamour/pak01_dir.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=0-3, 6-9\r\n\r\n",
        );
        assert!(mr_hdr.contains("200 OK"), "multi-range must return 200 OK full body");
        assert_eq!(mr_body.as_slice(), bank.dir_vpk_bytes.as_slice());

        // 8. GET /glamour/ returns 200 OK cleanly; PROPFIND Depth: infinity returns 403 Forbidden.
        let (dir_get, _) = http_req("GET /glamour/ HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert!(dir_get.contains("200 OK"));
        let (inf_hdr, _) = http_req(
            "PROPFIND /glamour/ HTTP/1.1\r\nHost: 127.0.0.1\r\nDepth: infinity\r\n\r\n",
        );
        assert!(inf_hdr.contains("403 Forbidden"));

        // 9. Percent-encoded valid filename succeeds; traversal/NUL/backslash rejected with 404.
        let (enc_ok_hdr, enc_ok_body) = http_req(
            "GET /glamour/pak01%5Fdir.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        );
        assert!(enc_ok_hdr.contains("200 OK"));
        assert_eq!(enc_ok_body.as_slice(), bank.dir_vpk_bytes.as_slice());

        for bad in [
            "/glamour/%2e%2e/pak01_dir.vpk",
            "/glamour/pak01_dir.vpk%00",
            "/glamour/..%5cpak01_dir.vpk",
            "/glamour/%2e%2e%2fpak01_dir.vpk",
            "/glamour/pak01%ZZdir.vpk",
        ] {
            let (hdr, _) = http_req(&format!("GET {bad} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"));
            assert!(hdr.contains("404 Not Found"), "expected 404 for {bad}, got: {hdr}");
        }

        dav.stop();
    }

    #[test]
    fn vfs_08_gameinfo_structural_scoping_quotes_comments_crlf_backslashes_and_backup_recovery() {
        use crate::gameinfo::recover_gameinfo_from_backup;

        let dir = unique_test_dir("vfs08_gameinfo");
        let complex_gi = concat!(
            "\"GameInfo\"\r\n",
            "{\r\n",
            "\tPGIVersion \"REAL_PGI\"\r\n",
            "\tToolsEnvironment\r\n",
            "\t{\r\n",
            "\t\tGame citadel/addons\r\n",
            "\t\tGame citadel/glamour\r\n",
            "\t}\r\n",
            "\tOtherSection\r\n",
            "\t{\r\n",
            "\t\tSearchPaths\r\n",
            "\t\t{\r\n",
            "\t\t\tGame citadel/addons\r\n",
            "\t\t}\r\n",
            "\t}\r\n",
            "\tFileSystem\r\n",
            "\t{\r\n",
            "\t\tSearchPaths\r\n",
            "\t\t{\r\n",
            "\t\t\t// Game citadel/glamour\r\n",
            "\t\t\t/*\r\n",
            "\t\t\tGame citadel/addons\r\n",
            "\t\t\tGame citadel/glamour\r\n",
            "\t\t\t*/\r\n",
            "\t\t\t\"Game+Mod\"\t\"citadel\\addons\" // user mods\r\n",
            "\t\t\tGame\tcitadel\r\n",
            "\t\t}\r\n",
            "\t}\r\n",
            "}\r\n",
        );
        std::fs::write(dir.join("gameinfo.gi"), complex_gi).unwrap();

        let res = install_glamour_search_path(&dir, "2026-12-09").unwrap();
        assert!(matches!(res, PatchOutcome::Installed { backup_path: Some(_) }));

        let patched = std::fs::read_to_string(dir.join("gameinfo.gi")).unwrap();
        assert!(patched.contains("\r\n"), "CRLF line endings must be preserved");
        // The inserted line MUST appear inside FileSystem -> SearchPaths right before `"Game+Mod" "citadel\addons"`.
        let fs_pos = patched.find("FileSystem").unwrap();
        let inserted_pos = patched[fs_pos..]
            .find("Game\t\t\t\tcitadel/glamour")
            .expect("glamour line must be inserted inside FileSystem::SearchPaths")
            + fs_pos;
        let anchor_pos = patched.find("\"Game+Mod\"\t\"citadel\\addons\"").unwrap();
        assert!(inserted_pos < anchor_pos);

        // Idempotent second install.
        assert_eq!(
            install_glamour_search_path(&dir, "2026-12-09").unwrap(),
            PatchOutcome::AlreadyInstalled
        );

        // Clean removal removes ONLY the inserted FileSystem::SearchPaths line, preserving comments & ToolsEnvironment!
        assert!(remove_glamour_search_path(&dir).unwrap());
        let restored = std::fs::read_to_string(dir.join("gameinfo.gi")).unwrap();
        assert_eq!(restored, complex_gi);

        // Also recognizes quoted/backslash existing glamour line inside SearchPaths.
        let quoted_glamour = complex_gi.replace(
            "\"Game+Mod\"\t\"citadel\\addons\"",
            "\"Game\"\t\"citadel\\\\glamour\"\r\n\t\t\t\"Game+Mod\"\t\"citadel\\addons\"",
        );
        std::fs::write(dir.join("gameinfo.gi"), &quoted_glamour).unwrap();
        assert_eq!(
            install_glamour_search_path(&dir, "2026-12-09").unwrap(),
            PatchOutcome::AlreadyInstalled
        );
        assert!(remove_glamour_search_path(&dir).unwrap());
        assert_eq!(
            std::fs::read_to_string(dir.join("gameinfo.gi")).unwrap(),
            complex_gi
        );

        // Missing anchor: must fail WITHOUT creating any stray backup file!
        let no_anchor_dir = unique_test_dir("vfs08_no_anchor");
        let no_anchor = "\"GameInfo\"\n{\n\tFileSystem\n\t{\n\t\tSearchPaths\n\t\t{\n\t\t\tMod other\n\t\t}\n\t}\n}\n";
        std::fs::write(no_anchor_dir.join("gameinfo.gi"), no_anchor).unwrap();
        assert!(install_glamour_search_path(&no_anchor_dir, "2026-12-09").is_err());
        assert!(
            !no_anchor_dir.join("gameinfo.gi.bak-2026-12-09").exists(),
            "failed anchor lookup must not leave behind a backup file"
        );

        // Backup recovery: valid gameinfo.gi is untouched; truncated/empty recovers newest valid backup.
        assert!(!recover_gameinfo_from_backup(&dir).unwrap());
        let older_bak = "\"GameInfo\"\n{\n\tPGIVersion \"OLD\"\n\tFileSystem\n\t{\n\t\tSearchPaths\n\t\t{\n\t\t\tGame citadel\n\t\t}\n\t}\n}\n";
        std::fs::write(dir.join("gameinfo.gi.bak-2026-12-01"), older_bak).unwrap();
        // Truncate gameinfo.gi as if power loss occurred mid-write.
        std::fs::write(dir.join("gameinfo.gi"), "").unwrap();
        assert!(recover_gameinfo_from_backup(&dir).unwrap());
        let recovered = std::fs::read_to_string(dir.join("gameinfo.gi")).unwrap();
        assert!(
            recovered.contains("REAL_PGI"),
            "must recover newest backup (2026-12-09), not older (2026-12-01)"
        );
        // No backup available -> returns Ok(false).
        std::fs::write(no_anchor_dir.join("gameinfo.gi"), "{ truncated").unwrap();
        assert!(!recover_gameinfo_from_backup(&no_anchor_dir).unwrap());

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&no_anchor_dir);
    }

    #[test]
    fn winfsp_abi_layout_and_virtual_fs_resolution() {
        use std::collections::BTreeMap;
        use std::mem::{offset_of, size_of};
        use std::path::Path;

        use crate::windows_mount::is_glamour_reparse_target;
        use crate::winfsp_fs::{
            FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY, FILE_DIRECTORY_FILE,
            FILE_NON_DIRECTORY_FILE, FSP_VOLUME_FLAG_CASE_PRESERVED_NAMES,
            FSP_VOLUME_FLAG_FLUSH_AND_PURGE_ON_CLEANUP,
            FSP_VOLUME_FLAG_POST_CLEANUP_WHEN_MODIFIED_ONLY, FSP_VOLUME_FLAG_READ_ONLY_VOLUME,
            FSP_VOLUME_FLAG_UNICODE_ON_DISK, FspFileSystemHeader, FspFileSystemInterface,
            FspFsctlDirInfoHeader, FspFsctlFileInfo, FspFsctlVolumeInfo, FspFsctlVolumeParams,
            STATUS_END_OF_FILE, STATUS_FILE_IS_A_DIRECTORY, STATUS_INVALID_PARAMETER,
            STATUS_NOT_A_DIRECTORY, STATUS_OBJECT_NAME_NOT_FOUND, STATUS_OBJECT_PATH_NOT_FOUND,
            WinFspFsState, WinFspNode, find_winfsp_dll_path, is_winfsp_installed,
            normalize_winfsp_mountpoint, validate_open_options,
        };

        // 1. Byte-exact WinFsp v2.2 C ABI layout assertions.
        assert_eq!(size_of::<FspFsctlVolumeParams>(), 504);
        assert_eq!(offset_of!(FspFsctlVolumeParams, file_info_timeout), 32);
        assert_eq!(offset_of!(FspFsctlVolumeParams, flags_v0), 36);
        assert_eq!(offset_of!(FspFsctlVolumeParams, prefix), 40);
        assert_eq!(offset_of!(FspFsctlVolumeParams, file_system_name), 424);
        assert_eq!(offset_of!(FspFsctlVolumeParams, flags_v1), 456);
        assert_eq!(size_of::<FspFsctlVolumeInfo>(), 88);
        assert_eq!(size_of::<FspFsctlFileInfo>(), 72);
        assert_eq!(size_of::<FspFsctlDirInfoHeader>(), 104);
        assert_eq!(offset_of!(FspFsctlDirInfoHeader, file_info), 8);
        assert_eq!(
            size_of::<FspFileSystemInterface>(),
            64 * size_of::<usize>()
        );
        #[cfg(target_pointer_width = "64")]
        assert_eq!(offset_of!(FspFileSystemHeader, user_context), 8);

        // 2. Non-Windows discovery stubs must cleanly return None / false.
        #[cfg(not(windows))]
        {
            assert!(find_winfsp_dll_path().is_none());
            assert!(!is_winfsp_installed());
        }
        #[cfg(windows)]
        {
            assert_eq!(is_winfsp_installed(), find_winfsp_dll_path().is_some());
        }

        // 3. Mountpoint normalization strips extended-length prefix and trailing backslashes.
        assert_eq!(
            normalize_winfsp_mountpoint(Path::new(r"\\?\C:\Games\Deadlock/game/citadel/glamour\")),
            r"C:\Games\Deadlock\game\citadel\glamour"
        );
        assert_eq!(
            normalize_winfsp_mountpoint(Path::new(r"\\?\UNC\fileserver\share\citadel\glamour\")),
            r"\\fileserver\share\citadel\glamour"
        );
        assert_eq!(
            normalize_winfsp_mountpoint(Path::new(r"\\.\C:\citadel\glamour///")),
            r"C:\citadel\glamour"
        );
        assert_eq!(
            normalize_winfsp_mountpoint(Path::new(r"C:\")),
            r"C:\"
        );
        assert_eq!(
            normalize_winfsp_mountpoint(Path::new(r"C:\citadel\glamour")),
            r"C:\citadel\glamour"
        );
        assert!(is_glamour_reparse_target(Path::new(r"\Device\Volume{1234}\")));
        assert!(is_glamour_reparse_target(Path::new(r"\\127.0.0.1@42000\glamour")));
        assert!(!is_glamour_reparse_target(Path::new(r"D:\MyUserMods\glamour")));

        // 4. Synthetic 2-hero bank: verify volume params, resolution, dir listing, and direct reads.
        let vanilla_model = b"VANILLA_NANO_MODEL_BYTES_0123456789".to_vec();
        let stock = build_synthetic_in_memory_vpk(&[(
            "models/heroes/nano/nano.vmdl_c",
            &vanilla_model,
        )]);
        let heroes = vec![
            HeroRootPaths {
                slug: "nano".into(),
                model_vmdl_c: Some("models/heroes/nano/nano.vmdl_c".into()),
                hero_soundevents_c: None,
                vo_soundevents_c: None,
            },
            HeroRootPaths {
                slug: "abrams".into(),
                model_vmdl_c: None,
                hero_soundevents_c: None,
                vo_soundevents_c: None,
            },
        ];
        let bank = Arc::new(VirtualVpkBank::build(&stock, &heroes, 2, false).unwrap());
        let fs = WinFspFsState::new(Arc::clone(&bank));

        let params = fs.build_volume_params();
        assert_eq!(params.version, 504);
        assert_eq!(params.sector_size, 4096);
        assert_eq!(params.sectors_per_allocation_unit, 1);
        assert_eq!(params.max_component_length, 255);
        assert_eq!(
            params.file_info_timeout, 0,
            "FileInfoTimeout MUST be 0 to disable FO_CACHE_SUPPORTED"
        );
        let expected_flags = FSP_VOLUME_FLAG_CASE_PRESERVED_NAMES
            | FSP_VOLUME_FLAG_UNICODE_ON_DISK
            | FSP_VOLUME_FLAG_READ_ONLY_VOLUME
            | FSP_VOLUME_FLAG_POST_CLEANUP_WHEN_MODIFIED_ONLY
            | FSP_VOLUME_FLAG_FLUSH_AND_PURGE_ON_CLEANUP;
        assert_eq!(params.flags_v0, expected_flags);
        let fs_name_len = params
            .file_system_name
            .iter()
            .position(|&c| c == 0)
            .unwrap();
        assert_eq!(
            String::from_utf16(&params.file_system_name[..fs_name_len]).unwrap(),
            "GlamourVFS"
        );

        let vol = fs.volume_info();
        assert!(vol.total_size >= 64 * 1024 * 1024);
        assert_eq!(vol.free_size, 0);
        assert_eq!(vol.volume_label_length, ("Glamour".len() * 2) as u16);
        assert_eq!(
            String::from_utf16(&vol.volume_label[..(vol.volume_label_length as usize / 2)]).unwrap(),
            "Glamour"
        );

        // Path resolution (case-insensitive, nested path error classification).
        assert_eq!(fs.resolve_path(r"\"), Ok(WinFspNode::Root));
        assert_eq!(fs.resolve_path(r"\pak01_dir.vpk"), Ok(WinFspNode::DirVpk));
        assert_eq!(fs.resolve_path(r"\PAK01_DIR.VPK"), Ok(WinFspNode::DirVpk));
        assert_eq!(fs.resolve_path(r"\pak01_001.vpk"), Ok(WinFspNode::Chunk(0)));
        assert_eq!(fs.resolve_path(r"\PAK01_002.VPK"), Ok(WinFspNode::Chunk(1)));
        assert_eq!(
            fs.resolve_path(r"\pak01_999.vpk"),
            Err(STATUS_OBJECT_NAME_NOT_FOUND)
        );
        assert_eq!(
            fs.resolve_path(r"\pak01_dir.vpk\child"),
            Err(STATUS_NOT_A_DIRECTORY)
        );
        assert_eq!(
            fs.resolve_path(r"\missing_dir\child"),
            Err(STATUS_OBJECT_PATH_NOT_FOUND)
        );

        // FileContext token round-trip & open option validation.
        for node in [WinFspNode::Root, WinFspNode::DirVpk, WinFspNode::Chunk(0), WinFspNode::Chunk(1)] {
            let tok = node.to_context_token();
            assert_ne!(tok, 0);
            assert_eq!(WinFspNode::from_context_token(tok, bank.chunks.len()), Some(node));
        }
        assert_eq!(WinFspNode::from_context_token(0, bank.chunks.len()), None);
        assert_eq!(WinFspNode::from_context_token(999, bank.chunks.len()), None);

        assert_eq!(
            validate_open_options(WinFspNode::DirVpk, FILE_DIRECTORY_FILE),
            Err(STATUS_NOT_A_DIRECTORY)
        );
        assert_eq!(
            validate_open_options(WinFspNode::Root, FILE_NON_DIRECTORY_FILE),
            Err(STATUS_FILE_IS_A_DIRECTORY)
        );
        assert!(validate_open_options(WinFspNode::Root, FILE_DIRECTORY_FILE).is_ok());
        assert!(validate_open_options(WinFspNode::Chunk(0), FILE_NON_DIRECTORY_FILE).is_ok());

        // File info & attributes.
        let root_info = fs.file_info(WinFspNode::Root).unwrap();
        assert_eq!(
            root_info.file_attributes,
            FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_READONLY
        );
        assert_ne!(root_info.creation_time, 0);
        let dir_info = fs.file_info(WinFspNode::DirVpk).unwrap();
        assert_eq!(dir_info.file_attributes, FILE_ATTRIBUTE_READONLY);
        assert_eq!(dir_info.file_size, bank.dir_vpk_bytes.len() as u64);
        assert!(dir_info.allocation_size >= dir_info.file_size);
        assert_eq!(dir_info.allocation_size % 4096, 0);

        // Sorted directory listing & marker resumption.
        let all_names: Vec<&str> = fs
            .entries_after_marker(None)
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        let mut expected: Vec<_> = (1..=bank.chunks.len())
            .map(|n| format!("pak01_{n:03}.vpk"))
            .collect();
        expected.push("pak01_dir.vpk".into());
        assert_eq!(all_names, expected);
        let after_first: Vec<&str> = fs
            .entries_after_marker(Some("PAK01_001.VPK"))
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(after_first, expected[1..]);
        assert!(fs.entries_after_marker(Some("pak01_dir.vpk")).is_empty());

        // Direct non-cached reads across live hero state swap.
        let mut dir_buf = vec![0u8; bank.dir_vpk_bytes.len()];
        assert_eq!(
            fs.read_node(WinFspNode::DirVpk, 0, &mut dir_buf),
            Ok(bank.dir_vpk_bytes.len())
        );
        assert_eq!(dir_buf.as_slice(), bank.dir_vpk_bytes.as_slice());
        assert_eq!(
            fs.read_node(WinFspNode::DirVpk, bank.dir_vpk_bytes.len() as u64, &mut [0u8; 4]),
            Err(STATUS_END_OF_FILE)
        );
        assert_eq!(
            fs.read_node(WinFspNode::Root, 0, &mut [0u8; 4]),
            Err(STATUS_INVALID_PARAMETER)
        );

        let model_slot = bank.chunks[0]
            .slots
            .iter()
            .find(|s| s.path == "models/heroes/nano/nano.vmdl_c")
            .unwrap();
        let mut slot_buf = vec![0u8; vanilla_model.len()];
        assert_eq!(
            fs.read_node(WinFspNode::Chunk(0), model_slot.offset, &mut slot_buf),
            Ok(vanilla_model.len())
        );
        assert_eq!(slot_buf, vanilla_model);

        let modded_model = b"MODDED_NANO_MODEL_BYTES_9876543210!".to_vec();
        let mut mod_files = BTreeMap::new();
        mod_files.insert("models/heroes/nano/nano.vmdl_c".into(), modded_model.clone());
        bank.set_hero_state("nano", HeroActiveState::from_files("mod@r0", 0, mod_files))
            .unwrap();

        assert_eq!(
            fs.read_node(WinFspNode::Chunk(0), model_slot.offset, &mut slot_buf),
            Ok(modded_model.len())
        );
        assert_eq!(slot_buf, modded_model);

        // Read a voice line from a second archive using only the directory entry,
        // just as a client with a held VPK handle does.
        let voice = "sounds/glamour/nano/r1/vo_sm_000.vsnd_c";
        let dir = VpkArchive::from_bytes(dir_buf).unwrap();
        let entry = dir.get(voice).unwrap();
        assert!(entry.archive_index as usize > heroes.len());
        assert!(entry.preload.is_empty());
        assert!(bank.locate_slot("abrams", voice).is_none());
        assert_eq!(bank.active_status().len(), heroes.len());
        let node = WinFspNode::Chunk(entry.archive_index as usize - 1);
        for audio in [b"voice one", b"voice two"] {
            bank.replace_hero_audio_layer("nano", "voice", 1, BTreeMap::from([
                (voice.into(), audio.to_vec()),
            ])).unwrap();
            let mut data = vec![0xff; entry.entry_length as usize];
            assert_eq!(fs.read_node(node, entry.entry_offset.into(), &mut data), Ok(data.len()));
            assert_eq!(&data[..audio.len()], b"voice one");
            assert!(data[audio.len()..].iter().all(|&b| b == 0));
            assert_eq!(bank.read_chunk(0, model_slot.offset, modded_model.len()), modded_model);
        }
    }

    #[test]
    fn dynamic_vo_vanilla_fallback_serves_stock_bytes_after_revert() {
        use std::collections::BTreeMap;

        let stock_vo = b"STOCK_DRIFTER_VO_HEADER_12_VALID_PAYLOAD".to_vec();
        let mod_vo = b"MODDED_DRIFTER_VO_PAYLOAD_XXXXXXXXXXXXXX".to_vec();
        let stock = build_synthetic_in_memory_vpk(&[(
            "sounds/vo/drifter/drifter_ping_01.vsnd_c",
            &stock_vo,
        )]);
        let heroes = vec![HeroRootPaths {
            slug: "drifter".into(),
            model_vmdl_c: None,
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        }];
        let bank = VirtualVpkBank::build(&stock, &heroes, 2, false).unwrap();

        let vo_slot_path = "sounds/glamour/drifter/r0/vo_sm_000.vsnd_c";
        let vo_slot = bank.chunks[0]
            .slots
            .iter()
            .find(|s| s.path == vo_slot_path)
            .expect("vo_sm_000 slot must exist");

        let mut fallbacks = BTreeMap::new();
        fallbacks.insert(
            vo_slot_path.to_string(),
            "sounds/vo/drifter/drifter_ping_01.vsnd_c".to_string(),
        );
        bank.register_vanilla_fallbacks("drifter", &fallbacks);

        let mut mod_files = BTreeMap::new();
        mod_files.insert(vo_slot_path.to_string(), mod_vo.clone());
        bank.set_hero_state("drifter", HeroActiveState::from_files("vo@r0", 0, mod_files))
            .unwrap();
        assert_eq!(
            bank.read_chunk(0, vo_slot.offset, mod_vo.len()),
            mod_vo,
            "active VO override should be served while mounted"
        );

        // An unrelated hero rotated audio. The cached event still points at r0.
        let next_slot = vo_slot_path.replace("/r0/", "/r1/");
        let voice = "sounds/vo/drifter/drifter_ping_01.vsnd_c".to_string();
        bank.register_vanilla_fallbacks("drifter", &BTreeMap::from([(next_slot.clone(), voice)]));
        bank.replace_hero_audio_layer(
            "drifter", "vo@r1", 1, BTreeMap::from([(next_slot.clone(), mod_vo.clone())]),
        ).unwrap();
        assert_eq!(bank.read_chunk(0, vo_slot.offset, mod_vo.len()), mod_vo);
        assert_eq!(bank.read_slot_exact_bytes(0, vo_slot_path).unwrap().as_slice(), mod_vo);

        // Slot numbers alone cannot identify VO across different packs.
        bank.register_vanilla_fallbacks("drifter", &BTreeMap::from([(
            next_slot, "sounds/vo/drifter/drifter_other.vsnd_c".into(),
        )]));
        assert_eq!(bank.read_chunk(0, vo_slot.offset, mod_vo.len()), mod_vo);

        // Reverting drifter to vanilla (or swapping to a non-VO SFX mod) must serve the stock
        // vanilla VO bytes instead of all-zero bytes (`Invalid header version: 0 != 12`).
        bank.set_hero_state("drifter", HeroActiveState::vanilla())
            .unwrap();
        assert_eq!(
            bank.read_chunk(0, vo_slot.offset, mod_vo.len()),
            mod_vo,
            "reverted VO slot must keep its original payload"
        );
        assert_eq!(
            bank.read_slot_exact_bytes(0, vo_slot_path)
                .as_deref()
                .map(Vec::as_slice),
            Some(stock_vo.as_slice())
        );
    }

    #[cfg(windows)]
    #[test]
    fn winfsp_direct_io_live_hotswap_on_held_handle() {
        use std::collections::BTreeMap;
        use std::fs::OpenOptions;
        use std::io::{Seek, SeekFrom};
        use std::os::windows::fs::OpenOptionsExt;
        use std::time::{Duration, Instant};

        use crate::windows_mount::{WindowsMountMode, WindowsMountSession};

        if !crate::winfsp_fs::is_winfsp_installed() {
            eprintln!(
                "[glamour-vfs] skipping winfsp_direct_io_live_hotswap_on_held_handle: WinFsp is not installed"
            );
            return;
        }

        let vanilla_model = b"VANILLA_NANO_MODEL_WINFSP_DIRECT_IO_00001".to_vec();
        let modded_model = b"MODDED_NANO_MODEL_WINFSP_HOTSWAP_LIVE_999".to_vec();
        let synced_model = b"SYNCED_NANO_MODEL_AFTER_GATE_RELEASE_7777".to_vec();
        assert_eq!(vanilla_model.len(), modded_model.len());
        assert_eq!(vanilla_model.len(), synced_model.len());

        let stock = build_synthetic_in_memory_vpk(&[(
            "models/heroes/nano/nano.vmdl_c",
            &vanilla_model,
        )]);
        let heroes = vec![
            HeroRootPaths {
                slug: "nano".into(),
                model_vmdl_c: Some("models/heroes/nano/nano.vmdl_c".into()),
                hero_soundevents_c: None,
                vo_soundevents_c: None,
            },
            HeroRootPaths {
                slug: "abrams".into(),
                model_vmdl_c: None,
                hero_soundevents_c: None,
                vo_soundevents_c: None,
            },
        ];
        let bank = Arc::new(VirtualVpkBank::build(&stock, &heroes, 2, false).unwrap());

        let citadel_dir = unique_test_dir("winfsp_live_hotswap");
        let mountpoint = citadel_dir.join("glamour");

        {
            let session = WindowsMountSession::mount(Arc::clone(&bank), &citadel_dir).unwrap();
            assert_eq!(
                session.mode(),
                &WindowsMountMode::WinFsp,
                "expected WinFsp live mount when WinFsp is installed (fallback: {:?})",
                session.fallback_reason()
            );

            // 1. Verify directory listing contains pak01_dir.vpk and pak01_001.vpk.
            let listed: Vec<String> = std::fs::read_dir(&mountpoint)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert!(listed.iter().any(|n| n.eq_ignore_ascii_case("pak01_dir.vpk")));
            assert!(listed.iter().any(|n| n.eq_ignore_ascii_case("pak01_001.vpk")));

            let mounted_vpk = VpkArchive::open(mountpoint.join("pak01_dir.vpk")).unwrap();
            let model_entry = mounted_vpk
                .get("models/heroes/nano/nano.vmdl_c")
                .expect("nano model slot must appear in mounted pak01_dir.vpk");
            let slot_off = model_entry.entry_offset as u64;

            // 2. Open pak01_001.vpk with FILE_SHARE_READ ONLY (share_mode = 1, matching deadlock.exe)
            //    and KEEP THIS HANDLE OPEN across live hero swaps!
            let mut held_chunk = OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(mountpoint.join("pak01_001.vpk"))
                .unwrap();

            let mut buf = vec![0u8; vanilla_model.len()];
            held_chunk.seek(SeekFrom::Start(slot_off)).unwrap();
            held_chunk.read_exact(&mut buf).unwrap();
            assert_eq!(buf, vanilla_model, "initial read must return vanilla bytes");

            // 3. Hot-swap to modded bytes WITHOUT closing the FILE_SHARE_READ handle!
            let mut mod_files = BTreeMap::new();
            mod_files.insert(
                "models/heroes/nano/nano.vmdl_c".into(),
                modded_model.clone(),
            );
            bank.set_hero_state("nano", HeroActiveState::from_files("mod@r0", 0, mod_files))
                .unwrap();

            held_chunk.seek(SeekFrom::Start(slot_off)).unwrap();
            held_chunk.read_exact(&mut buf).unwrap();
            assert_eq!(
                buf, modded_model,
                "held FILE_SHARE_READ handle MUST observe live swapped bytes with zero kernel cache staleness"
            );

            // 4. Verify HeroSyncGate blocks hero 0 chunk reads while pak01_dir.vpk reads immediately
            //    on another dispatcher thread!
            bank.begin_hero_sync("nano", Instant::now() + Duration::from_secs(3));
            let chunk_path = mountpoint.join("pak01_001.vpk");
            let read_len = synced_model.len();
            let reader_thread = std::thread::spawn(move || {
                let mut f = OpenOptions::new()
                    .read(true)
                    .share_mode(1)
                    .open(chunk_path)
                    .unwrap();
                f.seek(SeekFrom::Start(slot_off)).unwrap();
                let mut out = vec![0u8; read_len];
                f.read_exact(&mut out).unwrap();
                out
            });

            std::thread::sleep(Duration::from_millis(30));

            let t0 = Instant::now();
            let dir_bytes = std::fs::read(mountpoint.join("pak01_dir.vpk")).unwrap();
            assert!(
                t0.elapsed() < Duration::from_millis(500),
                "pak01_dir.vpk read was stalled by hero 0 HeroSyncGate ({:?})",
                t0.elapsed()
            );
            assert_eq!(dir_bytes.as_slice(), bank.dir_vpk_bytes.as_slice());

            let mut synced_files = BTreeMap::new();
            synced_files.insert(
                "models/heroes/nano/nano.vmdl_c".into(),
                synced_model.clone(),
            );
            bank.set_hero_state(
                "nano",
                HeroActiveState::from_files("synced@r0", 0, synced_files),
            )
            .unwrap();
            assert!(!bank.complete_hero_sync("nano"));

            let synced_read = reader_thread.join().unwrap();
            assert_eq!(
                synced_read, synced_model,
                "blocked chunk reader must wake up on HeroSyncGate completion and observe new bytes"
            );

            drop(held_chunk);
        }

        // 5. Dropping session cleanly removes the WinFsp mountpoint!
        assert!(
            std::fs::symlink_metadata(&mountpoint).is_err(),
            "mountpoint {} must be cleanly removed after session Drop",
            mountpoint.display()
        );
        let _ = std::fs::remove_dir_all(&citadel_dir);
    }

    fn make_synthetic_vrf_bytes(rerl_path: &str, trailing_byte: u8, trailing_len: usize) -> Vec<u8> {
        use glamour_vrf::hash::resource_id_hash;
        use glamour_vrf::vrf::{
            RESOURCE_HEADER_VERSION, RerEntry, VrfBlock, VrfResource, serialize_rerl,
        };
        VrfResource {
            header_version: RESOURCE_HEADER_VERSION,
            resource_version: 1,
            blocks: vec![VrfBlock {
                tag: *b"RERL",
                data: serialize_rerl(&[RerEntry {
                    resource_id: resource_id_hash(rerl_path),
                    path: rerl_path.into(),
                    flags: 0,
                }])
                .unwrap(),
            }],
            trailing_data: vec![trailing_byte; trailing_len],
        }
        .serialize()
        .unwrap()
    }

    #[test]
    fn audio_stream_keeps_its_header_and_tail_together_across_a_live_switch() {
        use crate::winfsp_fs::{WinFspFsState, WinFspNode};
        use std::collections::BTreeMap;

        let stock = build_synthetic_in_memory_vpk(&[]);
        let hero = HeroRootPaths {
            slug: "forge".into(),
            model_vmdl_c: None,
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        let bank = Arc::new(VirtualVpkBank::build(&stock, &[hero], 4, false).unwrap());
        let fs = WinFspFsState::new(Arc::clone(&bank));
        let path = "sounds/glamour/forge/r0/sfx_sm_000.vsnd_c";
        let slot = bank.chunks[0].slots.iter().find(|s| s.path == path).unwrap();
        let first = make_synthetic_vrf_bytes("sounds/first.vsnd", 0x11, 16384);
        let next = make_synthetic_vrf_bytes("sounds/second.vsnd", 0x22, 8192);
        bank.replace_hero_audio_layer("forge", "first", 0, BTreeMap::from([
            (path.to_string(), first.clone()),
        ])).unwrap();
        let head = bank.try_read_chunk_nonblocking(0, slot.offset, 4096).unwrap();
        assert_eq!(head, first[..4096]);
        bank.replace_hero_audio_layer("forge", "next", 1, BTreeMap::from([
            (path.replace("/r0/", "/r1/"), next.clone()),
        ])).unwrap();
        bank.reset_audio_read_tracker();
        assert_eq!(bank.read_slot_exact_bytes(0, path).unwrap().as_slice(), next);
        let mut tail = vec![0; first.len() - head.len() + 17];
        fs.read_node(WinFspNode::Chunk(0), slot.offset + 4096, &mut tail).unwrap();
        assert_eq!(tail[0], 0x11);
        assert_eq!(tail[..first.len() - head.len()], first[4096..]);
        assert_eq!(&tail[tail.len() - 17..], &[0; 17]);
        assert_eq!(bank.read_chunk(0, slot.offset, 4096), first[..4096]);
        assert_eq!(bank.read_chunk(0, slot.offset + 4096, 32), first[4096..4128]);
        bank.set_hero_state("forge", HeroActiveState::vanilla()).unwrap();
        bank.begin_match_visual_reads();
        assert_eq!(bank.read_chunk(0, slot.offset + 4096, 32), first[4096..4128]);
    }

    #[test]
    fn vrf_preload_guard_handshake_gate_and_visual_read_tracker() {
        use std::collections::{BTreeMap, HashMap};
        use std::time::{Duration, Instant};

        let vanilla_mdl = make_synthetic_vrf_bytes("models/heroes/nano/vanilla.vmat", 0x11, 333);
        let mod_a_mdl = make_synthetic_vrf_bytes("models/glamour/nano/r0/mat_00.vmat", 0x22, 517);
        let mod_b_mdl = make_synthetic_vrf_bytes("models/glamour/nano/r1/mat_00.vmat", 0x33, 709);
        let stock_snd = make_synthetic_vrf_bytes("sounds/vanilla_cast.vsnd", 0x44, 256);

        let stock = Arc::new(build_synthetic_in_memory_vpk(&[
            ("models/heroes/nano/nano.vmdl_c", &vanilla_mdl),
            ("sounds/heroes/nano/cast.vsnd_c", &stock_snd),
        ]));
        let mut static_inline = BTreeMap::new();
        static_inline.insert(
            "panorama/layout/glamour_drawer.vxml_c".to_string(),
            b"<root/>".to_vec(),
        );
        let mut extra_fb = HashMap::new();
        let mut nano_fb = HashMap::new();
        nano_fb.insert(
            "sounds/glamour/nano/r0/sfx_sm_000.vsnd_c".to_string(),
            "sounds/heroes/nano/cast.vsnd_c".to_string(),
        );
        extra_fb.insert("nano".to_string(), nano_fb);

        let hero = HeroRootPaths {
            slug: "nano".into(),
            model_vmdl_c: Some("models/heroes/nano/nano.vmdl_c".into()),
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        let bank = Arc::new(
            VirtualVpkBank::build_with_options_and_mmap_guard(
                stock,
                &[hero],
                &static_inline,
                &extra_fb,
                2,
                false,
                true,
            )
            .unwrap(),
        );
        assert!(bank.has_vrf_preload_guard());

        // Every external hero chunk entry in pak01_dir.vpk MUST have preload = [0x00] (disabling
        // Source 2 CPackedStore::MapFile), while static 0x7FFF inline entries have empty preload.
        let dir = VpkArchive::from_bytes((*bank.dir_vpk_bytes).clone()).unwrap();
        let mdl_entry = dir.get("models/heroes/nano/nano.vmdl_c").unwrap();
        assert_eq!(mdl_entry.archive_index, 1);
        assert_eq!(mdl_entry.preload, vec![0x00]);
        let ui_entry = dir.get("panorama/layout/glamour_drawer.vxml_c").unwrap();
        assert_eq!(ui_entry.archive_index, glamour_vrf::vpk::VPK_INLINE_ARCHIVE);
        assert_eq!(dir.read_entry("panorama/layout/glamour_drawer.vxml_c").unwrap(), b"<root/>");

        let mdl_slot = bank.chunks[0]
            .slots
            .iter()
            .find(|s| s.path == "models/heroes/nano/nano.vmdl_c")
            .unwrap()
            .clone();
        let sfx_slot = bank.chunks[0]
            .slots
            .iter()
            .find(|s| s.path == "sounds/glamour/nano/r0/sfx_sm_000.vsnd_c")
            .unwrap()
            .clone();

        // 1. Visual read tracker starts false, turns true after reading .vmdl_c, resets cleanly.
        assert!(!bank.was_hero_visual_read("nano"));
        let raw_vanilla = bank.read_logical_slot(0, &mdl_slot, mdl_slot.logical_capacity());
        let parsed_vanilla = VrfResource::parse(&raw_vanilla).unwrap();
        assert_eq!(
            parsed_vanilla.rerl_entries().unwrap()[0].path,
            "models/heroes/nano/vanilla.vmat"
        );
        assert!(bank.was_hero_visual_read("nano"));
        bank.reset_visual_read_tracker();
        assert!(!bank.was_hero_visual_read("nano"));

        // 2. Match handshake barrier holds ONLY visual reads (NOT audio reads) and transitions
        //    atomically into per-hero HeroSyncGate with zero race gap!
        bank.begin_match_handshake(Instant::now() + Duration::from_secs(2));
        // Audio read must NOT block while handshake is active.
        let t_audio = Instant::now();
        let raw_sfx = bank.read_logical_slot(0, &sfx_slot, 4096);
        assert!(
            t_audio.elapsed() < Duration::from_millis(200),
            "audio read must bypass match handshake barrier"
        );
        assert_eq!(
            VrfResource::parse(&raw_sfx).unwrap().rerl_entries().unwrap()[0].path,
            "sounds/vanilla_cast.vsnd"
        );
        assert!(
            !bank.was_hero_visual_read("nano"),
            "audio read must not mark visual read tracker"
        );

        let bank_reader = Arc::clone(&bank);
        let slot_reader = mdl_slot.clone();
        let reader = std::thread::spawn(move || {
            bank_reader.read_logical_slot(0, &slot_reader, 4096)
        });
        std::thread::sleep(Duration::from_millis(40));
        // Arm per-hero gate BEFORE releasing handshake (exact process_room_state ordering).
        bank.begin_hero_sync("nano", Instant::now() + Duration::from_secs(2));
        bank.release_match_handshake();
        std::thread::sleep(Duration::from_millis(40));
        assert!(bank.has_waiting_visual_read("nano"));
        assert!(!bank.was_hero_visual_read("nano"));
        // Streaming audio for the same hero must also bypass the skin download.
        let sound = bank.try_read_chunk_nonblocking(0, sfx_slot.offset, 32)
            .expect("audio read blocked by a visual download");
        let mut dst = [0; 32];
        assert_eq!(bank.read_chunk_into(0, sfx_slot.offset, &mut dst), 32);
        assert_eq!(sound, dst);
        assert!(bank.is_hero_syncing("nano"));
        // Now mount Mod A and complete per-hero gate; reader must see Mod A without timing out!
        let mut mod_a_files = BTreeMap::new();
        mod_a_files.insert("models/heroes/nano/nano.vmdl_c".into(), mod_a_mdl);
        bank.set_hero_state("nano", HeroActiveState::from_files("mod_a", 0, mod_a_files))
            .unwrap();
        assert!(!bank.complete_hero_sync("nano"));

        let read_a = reader.join().unwrap();
        assert!(!bank.has_waiting_visual_read("nano"));
        assert_eq!(
            VrfResource::parse(&read_a).unwrap().rerl_entries().unwrap()[0].path,
            "models/glamour/nano/r0/mat_00.vmat"
        );
        assert!(bank.was_hero_visual_read("nano"));

        // 3. Hot-swap to Mod B and verify logical read immediately returns Mod B.
        let mut mod_b_files = BTreeMap::new();
        mod_b_files.insert("models/heroes/nano/nano.vmdl_c".into(), mod_b_mdl);
        bank.set_hero_state("nano", HeroActiveState::from_files("mod_b", 1, mod_b_files))
            .unwrap();
        let read_b = bank.read_logical_slot(0, &mdl_slot, 4096);
        assert_eq!(
            VrfResource::parse(&read_b).unwrap().rerl_entries().unwrap()[0].path,
            "models/glamour/nano/r1/mat_00.vmat"
        );
    }

    #[cfg(windows)]
    #[test]
    fn winfsp_vrf_preload_guard_bypasses_stale_mmap_and_hotswaps_vrf_on_held_handle() {
        use std::collections::{BTreeMap, HashMap};
        use std::ffi::c_void;
        use std::fs::{File, OpenOptions};
        use std::io::{Seek, SeekFrom};
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;

        use crate::windows_mount::{WindowsMountMode, WindowsMountSession};

        if !crate::winfsp_fs::is_winfsp_installed() {
            eprintln!(
                "[glamour-vfs] skipping winfsp_vrf_preload_guard_bypasses_stale_mmap_and_hotswaps_vrf_on_held_handle: WinFsp is not installed"
            );
            return;
        }

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CreateFileMappingW(
                h_file: *mut c_void,
                lp_attrs: *const c_void,
                fl_protect: u32,
                max_high: u32,
                max_low: u32,
                lp_name: *const u16,
            ) -> *mut c_void;
            fn MapViewOfFile(
                h_map: *mut c_void,
                dw_access: u32,
                off_high: u32,
                off_low: u32,
                num_bytes: usize,
            ) -> *const u8;
            fn UnmapViewOfFile(lp_base: *const c_void) -> i32;
            fn CloseHandle(h_obj: *mut c_void) -> i32;
        }
        const PAGE_READONLY: u32 = 0x02;
        const FILE_MAP_READ: u32 = 0x0004;

        let vanilla_mdl = make_synthetic_vrf_bytes("models/heroes/nano/vanilla.vmat", 0x11, 1024);
        let mod_a_mdl = make_synthetic_vrf_bytes("models/glamour/nano/r0/mat_00.vmat", 0x22, 1024);
        let mod_b_mdl = make_synthetic_vrf_bytes("models/glamour/nano/r1/mat_00.vmat", 0x33, 1024);

        let stock = Arc::new(build_synthetic_in_memory_vpk(&[(
            "models/heroes/nano/nano.vmdl_c",
            &vanilla_mdl,
        )]));
        let hero = HeroRootPaths {
            slug: "nano".into(),
            model_vmdl_c: Some("models/heroes/nano/nano.vmdl_c".into()),
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        let bank = Arc::new(
            VirtualVpkBank::build_with_options_and_mmap_guard(
                stock,
                &[hero],
                &BTreeMap::new(),
                &HashMap::new(),
                2,
                false,
                true,
            )
            .unwrap(),
        );

        let citadel_dir = unique_test_dir("winfsp_preload_mmap_guard");
        let mountpoint = citadel_dir.join("glamour");
        {
            let session = WindowsMountSession::mount(Arc::clone(&bank), &citadel_dir).unwrap();
            assert_eq!(session.mode(), &WindowsMountMode::WinFsp);

            let mounted_vpk = VpkArchive::open(mountpoint.join("pak01_dir.vpk")).unwrap();
            let entry = mounted_vpk
                .get("models/heroes/nano/nano.vmdl_c")
                .expect("nano model entry in WinFsp pak01_dir.vpk");
            // CRITICAL: preload.len() == 1 guarantees Deadlock's CPackedStore::MapFile
            // (`cmpw $0x0, 0x18(%rdx); jne return_null`) NEVER calls CreateFileMappingA/MapViewOfFile!
            assert_eq!(
                entry.preload,
                vec![0x00],
                "hero chunk entry must carry 1-byte [0x00] preload to disable Source 2 VPK mmap"
            );

            // Simulate exact Deadlock CPackedStore::ReadData on a held FILE_SHARE_READ handle.
            let mut held = OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(mountpoint.join("pak01_001.vpk"))
                .unwrap();

            let read_cpackedstore = |f: &mut File| -> String {
                assert!(
                    !entry.preload.is_empty(),
                    "CPackedStore::MapFile must take ReadData fallback when preload_bytes != 0"
                );
                let mut out = entry.preload.clone();
                let mut tail = vec![0u8; 4095];
                f.seek(SeekFrom::Start(entry.entry_offset as u64)).unwrap();
                f.read_exact(&mut tail).unwrap();
                out.extend_from_slice(&tail);
                VrfResource::parse(&out)
                    .unwrap()
                    .rerl_entries()
                    .unwrap()[0]
                    .path
                    .clone()
            };

            assert_eq!(read_cpackedstore(&mut held), "models/heroes/nano/vanilla.vmat");

            let mut mod_a = BTreeMap::new();
            mod_a.insert("models/heroes/nano/nano.vmdl_c".into(), mod_a_mdl);
            bank.set_hero_state("nano", HeroActiveState::from_files("mod_a", 0, mod_a))
                .unwrap();
            assert_eq!(
                read_cpackedstore(&mut held),
                "models/glamour/nano/r0/mat_00.vmat",
                "held WinFsp handle MUST see Mod A immediately with zero stale mmap pages"
            );

            let mut mod_b = BTreeMap::new();
            mod_b.insert("models/heroes/nano/nano.vmdl_c".into(), mod_b_mdl);
            bank.set_hero_state("nano", HeroActiveState::from_files("mod_b", 1, mod_b))
                .unwrap();
            assert_eq!(
                read_cpackedstore(&mut held),
                "models/glamour/nano/r1/mat_00.vmat",
                "held WinFsp handle MUST see Mod B immediately"
            );

            bank.set_hero_state("nano", HeroActiveState::vanilla()).unwrap();
            assert_eq!(
                read_cpackedstore(&mut held),
                "models/heroes/nano/vanilla.vmat",
                "held WinFsp handle MUST revert cleanly to vanilla"
            );

            // Also confirm why the preload guard is mandatory on Windows: if a caller ignores
            // preload_bytes and explicitly creates a Win32 section mapping on WinFsp, verify the
            // Win32 mapping API works cleanly without crashing WinFsp and unmaps cleanly.
            unsafe {
                let h_map = CreateFileMappingW(
                    held.as_raw_handle(),
                    std::ptr::null(),
                    PAGE_READONLY,
                    0,
                    0,
                    std::ptr::null(),
                );
                if !h_map.is_null() {
                    let view = MapViewOfFile(h_map, FILE_MAP_READ, 0, 0, 4096);
                    if !view.is_null() {
                        let _ = UnmapViewOfFile(view as *const c_void);
                    }
                    let _ = CloseHandle(h_map);
                }
            }
            drop(held);
        }
        let _ = std::fs::remove_dir_all(&citadel_dir);
    }

    #[test]
    fn round2_vfs_non_ascii_winfsp_webdav_range_sync_etag_and_gameinfo_comments() {
        use std::io::Write;
        use std::net::TcpStream;
        use std::time::{Duration, Instant};

        // 1. normalize_winfsp_mountpoint must never panic on non-ASCII Windows paths or UNC paths.
        assert_eq!(
            crate::winfsp_fs::normalize_winfsp_mountpoint(Path::new(
                r"D:\Игры\Deadlock\game\citadel\glamour\"
            )),
            r"D:\Игры\Deadlock\game\citadel\glamour"
        );
        assert_eq!(
            crate::winfsp_fs::normalize_winfsp_mountpoint(Path::new(
                "D:/游戏/Deadlock/glamour/"
            )),
            r"D:\游戏\Deadlock\glamour"
        );
        assert_eq!(
            crate::winfsp_fs::normalize_winfsp_mountpoint(Path::new(
                r"\\?\unc\filesrv\share\glamour\"
            )),
            r"\\filesrv\share\glamour"
        );

        // 2. WebDAV: non-ASCII Range header must not panic, and GET waits on HeroSyncGate BEFORE ETag.
        let stock = build_synthetic_in_memory_vpk(&[]);
        let hero = HeroRootPaths {
            slug: "nano".into(),
            model_vmdl_c: None,
            hero_soundevents_c: None,
            vo_soundevents_c: None,
        };
        let bank = Arc::new(VirtualVpkBank::build(&stock, &[hero], 2, false).unwrap());
        let dav = crate::webdav::spawn_loopback_webdav(Arc::clone(&bank), 0).unwrap();

        // 2a. Non-ASCII Range header ("a€€" has multi-byte UTF-8 across byte index 6) does not panic!
        {
            let mut s = TcpStream::connect(dav.addr).unwrap();
            s.write_all(
                "GET /glamour/pak01_dir.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: a€€\r\nConnection: close\r\n\r\n"
                    .as_bytes(),
            )
            .unwrap();
            let mut raw = Vec::new();
            s.read_to_end(&mut raw).unwrap();
            let head = String::from_utf8_lossy(&raw[..raw.len().min(64)]);
            assert!(
                head.starts_with("HTTP/1.1 200") || head.starts_with("HTTP/1.1 416"),
                "malformed non-ASCII Range header must respond cleanly without panicking: {head:?}"
            );
        }

        // 2b. Arm HeroSyncGate, start GET /glamour/pak01_001.vpk, mutate state + complete sync -> ETag reflects new state!
        let v_before = bank.state_version();
        bank.begin_hero_sync("nano", Instant::now() + Duration::from_secs(2));
        let addr = dav.addr;
        let reader = std::thread::spawn(move || {
            let mut s = TcpStream::connect(addr).unwrap();
            s.write_all(
                b"GET /glamour/pak01_001.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=0-15\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
            let mut buf = Vec::new();
            s.read_to_end(&mut buf).unwrap();
            String::from_utf8_lossy(&buf).into_owned()
        });
        std::thread::sleep(Duration::from_millis(30));
        let mut files = std::collections::BTreeMap::new();
        files.insert("models/glamour/nano/r0/mat_00.vmat_c".into(), b"SYNCED".to_vec());
        bank.set_hero_state("nano", HeroActiveState::from_files("synced@r0", 0, files))
            .unwrap();
        let v_after = bank.state_version();
        assert!(v_after > v_before);
        let _ = bank.complete_hero_sync("nano");
        let resp = reader.join().unwrap();
        assert!(resp.starts_with("HTTP/1.1 206"), "unexpected response: {resp}");
        assert!(
            resp.contains(&format!("-v{v_after}\"")),
            "WebDAV ETag must reflect post-sync state_version v{v_after}, got headers: {resp}"
        );
        dav.stop();

        // 3. gameinfo.gi block-comment & brace-sharing lines must not corrupt syntax on install or remove.
        let gi_dir = unique_test_dir("round2_gi_comments");
        let sample = "\"GameInfo\"\n{\n\tSearchPaths { /* comment\n\t\tGame citadel/addons\n\t\t*/ Game citadel/addons\n\t\tGame citadel\n\t}\n}\n";
        std::fs::write(gi_dir.join("gameinfo.gi"), sample).unwrap();
        let out = install_glamour_search_path(&gi_dir, "2026-12-10").unwrap();
        assert!(matches!(out, PatchOutcome::Installed { .. }));
        let patched = std::fs::read_to_string(gi_dir.join("gameinfo.gi")).unwrap();
        let end_comment = patched.find("*/").unwrap();
        let glamour_pos = patched.find("citadel/glamour").unwrap();
        let addons_pos = patched[end_comment..].find("citadel/addons").unwrap() + end_comment;
        assert!(
            glamour_pos > end_comment && glamour_pos < addons_pos,
            "Game citadel/glamour must land AFTER closing `*/` and BEFORE active Game citadel/addons:\n{patched}"
        );
        assert!(remove_glamour_search_path(&gi_dir).unwrap());
        let restored = std::fs::read_to_string(gi_dir.join("gameinfo.gi")).unwrap();
        assert!(!restored.contains("citadel/glamour"));
        assert!(restored.contains("*/"));
        assert!(restored.contains("SearchPaths {"));

        // 3b. Brace-sharing removal: `Game citadel/glamour }` must preserve closing `}`!
        let brace_sample = "\"GameInfo\"\n{\n\tSearchPaths\n\t{\n\t\tGame citadel/addons\n\t\tGame citadel/glamour }\n}\n";
        std::fs::write(gi_dir.join("gameinfo.gi"), brace_sample).unwrap();
        assert!(remove_glamour_search_path(&gi_dir).unwrap());
        let after_brace = std::fs::read_to_string(gi_dir.join("gameinfo.gi")).unwrap();
        assert!(!after_brace.contains("citadel/glamour"));
        assert_eq!(
            after_brace.matches('{').count(),
            after_brace.matches('}').count(),
            "removing brace-sharing Game citadel/glamour must keep braces balanced:\n{after_brace}"
        );

        let _ = std::fs::remove_dir_all(&gi_dir);
    }
}
