#[cfg(target_os = "linux")]
pub mod fuse_fs;
pub mod gameinfo;
pub mod layout;
pub mod webdav;
pub mod windows_mount;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("VRF error: {0}")]
    Vrf(#[from] synclock_vrf::Error),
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

    use synclock_vrf::remap::{HeroRootPaths, remap_hero_mod};
    use synclock_vrf::vpk::VpkArchive;
    use synclock_vrf::vrf::VrfResource;

    #[cfg(target_os = "linux")]
    use crate::fuse_fs::SynclockFuseFs;
    use crate::gameinfo::{PatchOutcome, install_synclock_search_path, remove_synclock_search_path};
    use crate::layout::{HeroActiveState, VirtualVpkBank};

    const DEADLOCK_STOCK_VPK: &str =
        "/mnt/fast/SteamLibrary/steamapps/common/Deadlock/game/citadel/pak01_dir.vpk";
    const SWEDISH_CALICO_VPK: &str =
        "/home/random/Projects/GameDev/mods/deadlock/swedish-calico/build/pak01_dir.vpk";
    const ED_EDD_EDDY_VPK: &str =
        "/home/random/Projects/GameDev/mods/deadlock/ed-edd-n-eddy-sfx/dist/ed_edd_n_eddy_sfx_dir.vpk";

    #[test]
    fn gameinfo_patch_and_remove_preserves_pgi_and_addons() {
        let tmp = std::env::temp_dir().join(format!("synclock_gi_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let sample = "\"GameInfo\"\n{\n\tPGIVersion \"ABC123\"\n\tSearchPaths\n\t{\n\t\tMod citadel\n\t\tGame citadel/addons\n\t\tGame citadel\n\t}\n}\n";
        std::fs::write(tmp.join("gameinfo.gi"), sample).unwrap();

        let r1 = install_synclock_search_path(&tmp, "2026-12-08").unwrap();
        assert!(matches!(r1, PatchOutcome::Installed { backup_path: Some(_) }));
        assert!(tmp.join("gameinfo.gi.bak-2026-12-08").exists());

        let patched = std::fs::read_to_string(tmp.join("gameinfo.gi")).unwrap();
        let sync_pos = patched.find("citadel/synclock").unwrap();
        let addons_pos = patched.find("citadel/addons").unwrap();
        assert!(sync_pos < addons_pos, "synclock must precede addons");
        assert!(patched.contains("PGIVersion \"ABC123\""));

        // Idempotent second call.
        assert_eq!(
            install_synclock_search_path(&tmp, "2026-12-08").unwrap(),
            PatchOutcome::AlreadyInstalled
        );

        // Clean removal restores original content identically.
        assert!(remove_synclock_search_path(&tmp).unwrap());
        let restored = std::fs::read_to_string(tmp.join("gameinfo.gi")).unwrap();
        assert_eq!(restored, sample);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// End-to-end FUSE `direct_io` breakthrough verification:
    /// Holds ONE open `O_RDONLY` file handle on `pak01_001.vpk` & `pak01_002.vpk` (simulating
    /// Deadlock's cached `CPackedStore` chunk handle) while flipping State A (vanilla) ->
    /// State B (`swedish-calico` @ r0 + `ed-edd-n-eddy` Abrams @ r0) -> State C (r1) -> vanilla!
    #[cfg(target_os = "linux")]
    #[test]
    fn fuse_direct_io_live_hotswap_on_held_fd_with_real_deadlock_mods() {
        if !Path::new(DEADLOCK_STOCK_VPK).exists()
            || !Path::new(SWEDISH_CALICO_VPK).exists()
            || !Path::new(ED_EDD_EDDY_VPK).exists()
        {
            return;
        }

        let stock = VpkArchive::open(DEADLOCK_STOCK_VPK).unwrap();
        let calico_mod = VpkArchive::open(SWEDISH_CALICO_VPK).unwrap();
        let ed_mod = VpkArchive::open(ED_EDD_EDDY_VPK).unwrap();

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

        let mountpoint = std::env::temp_dir().join(format!("synclock_fuse_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&mountpoint);
        let session = SynclockFuseFs::spawn_mount(Arc::clone(&bank), &mountpoint).unwrap();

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
        // Vanilla model references stock nanov2_body.vmat (NOT synclock slot)
        assert!(
            vrf_nano_a
                .rerl_entries()
                .unwrap()
                .iter()
                .all(|e| !e.path.contains("synclock"))
        );

        let raw_abr_a =
            read_exact_slot(&mut abrams_fd, abrams_entry.entry_offset, abrams_entry.entry_length);
        let vrf_abr_a = VrfResource::parse(&raw_abr_a).unwrap();
        assert!(
            vrf_abr_a
                .kv3_strings_in(b"DATA")
                .unwrap()
                .iter()
                .all(|s| !s.contains("synclock"))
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
                .any(|e| e.path.starts_with("models/synclock/nano/r0/mat_")),
            "held fd did not observe live hot-swap to swedish-calico@r0!"
        );

        // Also verify slotted material & texture read cleanly through the mounted VPK!
        let mat0_entry = mounted_vpk
            .get("models/synclock/nano/r0/mat_00.vmat_c")
            .unwrap();
        let mat0_raw = read_exact_slot(&mut nano_fd, mat0_entry.entry_offset, mat0_entry.entry_length);
        let mat0_vrf = VrfResource::parse(&mat0_raw).unwrap();
        assert!(
            mat0_vrf
                .rerl_entries()
                .unwrap()
                .iter()
                .any(|e| e.path.starts_with("models/synclock/nano/r0/tex_"))
        );

        let raw_abr_b =
            read_exact_slot(&mut abrams_fd, abrams_entry.entry_offset, abrams_entry.entry_length);
        let vrf_abr_b = VrfResource::parse(&raw_abr_b).unwrap();
        assert!(
            vrf_abr_b
                .kv3_strings_in(b"DATA")
                .unwrap()
                .iter()
                .any(|s| s.starts_with("sounds/synclock/abrams/r0/sfx_")),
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
                .any(|e| e.path.starts_with("models/synclock/nano/r1/mat_"))
        );

        let raw_abr_c =
            read_exact_slot(&mut abrams_fd, abrams_entry.entry_offset, abrams_entry.entry_length);
        let vrf_abr_c = VrfResource::parse(&raw_abr_c).unwrap();
        assert!(
            vrf_abr_c
                .kv3_strings_in(b"DATA")
                .unwrap()
                .iter()
                .any(|s| s.starts_with("sounds/synclock/abrams/r1/sfx_"))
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
                .all(|e| !e.path.contains("synclock"))
        );

        drop(nano_fd);
        drop(abrams_fd);
        drop(session);
        let _ = std::fs::remove_dir_all(&mountpoint);
    }

    #[test]
    fn hero_sync_gate_waits_for_completion_and_falls_back_cleanly_on_timeout() {
        if !Path::new(DEADLOCK_STOCK_VPK).exists() {
            return;
        }
        use std::time::{Duration, Instant};

        let stock = VpkArchive::open(DEADLOCK_STOCK_VPK).unwrap();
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
        if !Path::new(DEADLOCK_STOCK_VPK).exists() || !Path::new(SWEDISH_CALICO_VPK).exists() {
            return;
        }
        use std::io::Write;
        use std::net::TcpStream;
        use crate::webdav::spawn_loopback_webdav;

        let stock = VpkArchive::open(DEADLOCK_STOCK_VPK).unwrap();
        let calico_mod = VpkArchive::open(SWEDISH_CALICO_VPK).unwrap();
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

        // Also verify `/synclock/` path prefix serves identical live swapped bytes!
        let synclock_hdr = get_first(
            "GET /synclock/pak01_001.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=0-15\r\n\r\n",
        );
        assert_eq!(synclock_hdr, mod_hdr);

        dav.stop();
    }

    fn build_synthetic_stock_vpk(dir: &Path) -> VpkArchive {
        use synclock_vrf::vpk::build_vpk_v2_dir;

        std::fs::create_dir_all(dir).unwrap();
        let bytes = build_vpk_v2_dir(&[], &[]).unwrap();
        let path = dir.join("pak01_dir.vpk");
        std::fs::write(&path, bytes).unwrap();
        VpkArchive::open(path).unwrap()
    }

    #[test]
    fn webdav_synclock_routes_propfind_options_head_range_and_404() {
        use std::collections::BTreeMap;
        use std::io::Write;
        use std::net::TcpStream;

        use crate::webdav::spawn_loopback_webdav;

        let tmp = std::env::temp_dir().join(format!("synclock_dav_routes_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let stock = build_synthetic_stock_vpk(&tmp);

        let mut static_inline = BTreeMap::new();
        static_inline.insert(
            "panorama/layout/synclock_menu.xml".to_string(),
            b"<root><Label text=\"Synclock\"/></root>".to_vec(),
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
        let mat_payload = b"SYNCLOCK_MAT_PAYLOAD_0123456789ABCDEF".to_vec();
        mod_files.insert(
            "models/synclock/nano/r0/mat_00.vmat_c".to_string(),
            mat_payload.clone(),
        );
        bank.set_hero_state("nano", HeroActiveState::from_files("test-mat@r0", 0, mod_files))
            .unwrap();

        let dav = spawn_loopback_webdav(Arc::clone(&bank), 0).unwrap();
        assert_eq!(
            dav.unc_synclock_dir(),
            format!(r"\\127.0.0.1@{}\DavWWWRoot\synclock", dav.addr.port())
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
            "OPTIONS /synclock/ HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        ));
        assert!(opt_hdr.contains("200 OK"));
        assert!(opt_hdr.contains("DAV: 1"));
        assert!(opt_hdr.contains("MS-Author-Via: DAV"));

        // PROPFIND / lists /synclock/, /pak01_dir.vpk, and /pak01_001.vpk
        let (pf_root_hdr, pf_root_body) = split_resp(http_req(
            "PROPFIND / HTTP/1.1\r\nHost: 127.0.0.1\r\nDepth: 1\r\n\r\n",
        ));
        let pf_root_xml = String::from_utf8(pf_root_body).unwrap();
        assert!(pf_root_hdr.contains("207 Multi-Status"));
        assert!(pf_root_xml.contains("<D:href>/synclock/</D:href>"));
        assert!(pf_root_xml.contains("<D:href>/pak01_dir.vpk</D:href>"));
        assert!(pf_root_xml.contains("<D:href>/pak01_001.vpk</D:href>"));

        // PROPFIND /synclock/ with XML body + Content-Length (mimicking Windows mrxdav.sys)
        let pf_req_body = "<?xml version=\"1.0\"?><D:propfind xmlns:D=\"DAV:\"><D:allprop/></D:propfind>";
        let (pf_sc_hdr, pf_sc_body) = split_resp(http_req(&format!(
            "PROPFIND /synclock/ HTTP/1.1\r\nHost: 127.0.0.1\r\nDepth: 1\r\nContent-Length: {}\r\n\r\n{}",
            pf_req_body.len(),
            pf_req_body
        )));
        let pf_sc_xml = String::from_utf8(pf_sc_body).unwrap();
        assert!(pf_sc_hdr.contains("207 Multi-Status"));
        assert!(pf_sc_xml.contains("<D:href>/synclock/</D:href>"));
        assert!(pf_sc_xml.contains("<D:href>/synclock/pak01_dir.vpk</D:href>"));
        assert!(pf_sc_xml.contains("<D:href>/synclock/pak01_001.vpk</D:href>"));

        // PROPFIND /synclock with Depth: 0 returns only the collection itself (no children)
        let (pf_d0_hdr, pf_d0_body) = split_resp(http_req(
            "PROPFIND /synclock HTTP/1.1\r\nHost: 127.0.0.1\r\nDepth: 0\r\n\r\n",
        ));
        let pf_d0_xml = String::from_utf8(pf_d0_body).unwrap();
        assert!(pf_d0_hdr.contains("207 Multi-Status"));
        assert!(pf_d0_xml.contains("<D:href>/synclock/</D:href>"));
        assert!(!pf_d0_xml.contains("pak01_dir.vpk"));

        // PROPFIND /DavWWWRoot/synclock/ preserves DavWWWRoot prefix
        let (pf_dav_hdr, pf_dav_body) = split_resp(http_req(
            "PROPFIND /DavWWWRoot/synclock/ HTTP/1.1\r\nHost: 127.0.0.1\r\nDepth: 1\r\n\r\n",
        ));
        let pf_dav_xml = String::from_utf8(pf_dav_body).unwrap();
        assert!(pf_dav_hdr.contains("207 Multi-Status"));
        assert!(pf_dav_xml.contains("<D:href>/DavWWWRoot/synclock/pak01_dir.vpk</D:href>"));

        // PROPFIND & GET on non-existent or traversal paths return 404 Not Found
        let (nf1, _) = split_resp(http_req(
            "PROPFIND /synclock/desktop.ini HTTP/1.1\r\nHost: 127.0.0.1\r\nDepth: 0\r\n\r\n",
        ));
        assert!(nf1.contains("404 Not Found"));
        let (nf2, _) = split_resp(http_req(
            "GET /synclock/../pak01_dir.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        ));
        assert!(nf2.contains("404 Not Found"));
        let (nf3, _) = split_resp(http_req(
            "GET /otherdir/pak01_dir.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        ));
        assert!(nf3.contains("404 Not Found"));

        // HEAD & GET on /synclock/pak01_dir.vpk
        let (head_hdr, head_body) = split_resp(http_req(
            "HEAD /synclock/pak01_dir.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        ));
        assert!(head_hdr.contains("200 OK"));
        assert!(head_hdr.contains(&format!("Content-Length: {}", bank.dir_vpk_bytes.len())));
        assert!(head_body.is_empty());

        let (get_dir_hdr, get_dir_body) = split_resp(http_req(
            "GET /synclock/pak01_dir.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        ));
        assert!(get_dir_hdr.contains("200 OK"));
        assert_eq!(get_dir_body.as_slice(), bank.dir_vpk_bytes.as_slice());

        // Range read on /synclock/pak01_001.vpk returns active modded slot payload
        let (range_hdr, range_body) = split_resp(http_req(&format!(
            "GET /synclock/pak01_001.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=0-{}\r\n\r\n",
            mat_payload.len() - 1
        )));
        assert!(range_hdr.contains("206 Partial Content"));
        assert_eq!(range_body, mat_payload);

        // Suffix range `bytes=-4` works on /synclock/pak01_dir.vpk
        let (suf_hdr, suf_body) = split_resp(http_req(
            "GET /synclock/pak01_dir.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=-4\r\n\r\n",
        ));
        assert!(suf_hdr.contains("206 Partial Content"));
        assert_eq!(
            suf_body.as_slice(),
            &bank.dir_vpk_bytes[bank.dir_vpk_bytes.len() - 4..]
        );

        // Invalid range returns 416 Range Not Satisfiable
        let (bad_range_hdr, _) = split_resp(http_req(
            "GET /synclock/pak01_dir.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=999999999-\r\n\r\n",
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

        let tmp = std::env::temp_dir().join(format!("synclock_winmount_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let stock = build_synthetic_stock_vpk(&tmp.join("stock"));

        let mut static_inline = BTreeMap::new();
        let ui_xml = b"<root><Panel id=\"SynclockHud\"/></root>".to_vec();
        static_inline.insert("panorama/layout/synclock_hud.xml".to_string(), ui_xml.clone());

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
            "models/synclock/nano/r0/mat_00.vmat_c".to_string(),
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
            compact_vpk.read_entry("panorama/layout/synclock_hud.xml").unwrap(),
            ui_xml
        );
        assert_eq!(
            compact_vpk
                .read_entry("models/synclock/nano/r0/mat_00.vmat_c")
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
                    assert!(unc.ends_with(r"\DavWWWRoot\synclock"));
                    Err("simulated WebClient disabled".into())
                },
            )
            .unwrap();
            assert_eq!(session.mode(), &WindowsMountMode::DirectMaterialized);
            assert_eq!(session.fallback_reason(), Some("simulated WebClient disabled"));
            let dir_vpk = citadel_fb.join("synclock/pak01_dir.vpk");
            assert!(dir_vpk.exists());

            // Place an unrelated user file inside `synclock/` and ensure refresh + Drop never touch it!
            let user_file = citadel_fb.join("synclock/keep_me.txt");
            std::fs::write(&user_file, b"user data").unwrap();
            let refreshed = session.refresh_materialized().unwrap().unwrap();
            assert_eq!(refreshed.entry_count, 2);
            assert!(user_file.exists());
        }
        assert!(!citadel_fb.join("synclock/pak01_dir.vpk").exists());
        assert_eq!(
            std::fs::read(citadel_fb.join("synclock/keep_me.txt")).unwrap(),
            b"user data"
        );

        // 3. Clean DirectMaterialized directory removes both pak01_dir.vpk AND empty synclock/ on Drop.
        let citadel_clean = tmp.join("citadel_clean");
        std::fs::create_dir_all(&citadel_clean).unwrap();
        {
            let session =
                WindowsMountSession::mount_direct_fallback(Arc::clone(&bank), &citadel_clean)
                    .unwrap();
            assert_eq!(session.mode(), &WindowsMountMode::DirectMaterialized);
            assert!(citadel_clean.join("synclock/pak01_dir.vpk").exists());
        }
        assert!(!citadel_clean.join("synclock").exists());

        // 4. Existing non-synclock user files prevent symlink replacement and select DirectMaterialized safely.
        let citadel_existing = tmp.join("citadel_existing_user_files");
        std::fs::create_dir_all(citadel_existing.join("synclock")).unwrap();
        std::fs::write(citadel_existing.join("synclock/custom.txt"), b"preserve").unwrap();
        {
            let session = WindowsMountSession::mount_with_connector(
                Arc::clone(&bank),
                &citadel_existing,
                |_, _, _| panic!("connector should not run when user files exist at mountpoint"),
            )
            .unwrap();
            assert_eq!(session.mode(), &WindowsMountMode::DirectMaterialized);
            assert!(citadel_existing.join("synclock/pak01_dir.vpk").exists());
        }
        assert!(!citadel_existing.join("synclock/pak01_dir.vpk").exists());
        assert_eq!(
            std::fs::read(citadel_existing.join("synclock/custom.txt")).unwrap(),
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
            std::os::unix::fs::symlink(&fake_unc_backing, citadel_dav.join("synclock")).unwrap();

            let bound_port: u16;
            {
                let session = WindowsMountSession::mount_with_connector(
                    Arc::clone(&bank),
                    &citadel_dav,
                    |mountpoint, unc_target, expected_len| {
                        assert_eq!(expected_len, bank.dir_vpk_bytes.len() as u64);
                        assert!(unc_target.ends_with(r"\DavWWWRoot\synclock"));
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
                            &format!(r"\\127.0.0.1@{port}\DavWWWRoot\synclock")
                        );
                    }
                    other => panic!("expected LoopbackWebDav, got {other:?}"),
                }

                // Live loopback server serves /synclock/pak01_dir.vpk while session is alive.
                let mut s = TcpStream::connect(("127.0.0.1", bound_port)).unwrap();
                s.write_all(b"HEAD /synclock/pak01_dir.vpk HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
                    .unwrap();
                let mut resp = String::new();
                s.read_to_string(&mut resp).unwrap();
                assert!(resp.contains("200 OK"));
                assert!(citadel_dav.join("synclock").symlink_metadata().unwrap().file_type().is_symlink());
            }

            // After Drop: symlink is gone AND loopback WebDAV listener is stopped!
            assert!(std::fs::symlink_metadata(citadel_dav.join("synclock")).is_err());
            assert!(TcpStream::connect(("127.0.0.1", bound_port)).is_err());
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn compact_fallback_with_real_deadlock_mods_omits_unmodded_hero_soundevents() {
        if !Path::new(DEADLOCK_STOCK_VPK).exists()
            || !Path::new(SWEDISH_CALICO_VPK).exists()
            || !Path::new(ED_EDD_EDDY_VPK).exists()
        {
            return;
        }
        use std::collections::{BTreeMap, HashMap};

        use synclock_vrf::sound_switch::{
            EIGHT_TRACK_SOUNDSTACK_PATH, HeroSoundSlotPlan, build_convar_8track_soundstack,
        };

        use crate::windows_mount::materialize_compact_fallback;

        let stock = Arc::new(VpkArchive::open(DEADLOCK_STOCK_VPK).unwrap());
        let calico_mod = VpkArchive::open(SWEDISH_CALICO_VPK).unwrap();
        let ed_mod = VpkArchive::open(ED_EDD_EDDY_VPK).unwrap();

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
            "panorama/layout/synclock_overlay.xml".to_string(),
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

        let tmp = std::env::temp_dir().join(format!("synclock_compact_real_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let report = materialize_compact_fallback(&bank, &tmp).unwrap();

        assert_eq!(report.active_heroes, 2);
        let vpk = VpkArchive::open(&report.dir_vpk_path).unwrap();

        // Static UI + patched soundstack present.
        assert!(vpk.contains("panorama/layout/synclock_overlay.xml"));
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
                .any(|e| e.path.starts_with("models/synclock/nano/r0/mat_"))
        );
        assert!(vpk.contains("models/synclock/nano/r0/mat_00.vmat_c"));

        // Active modded Abrams multi-gen soundevents + audio slots present.
        assert!(vpk.contains("soundevents/hero/abrams.vsndevts_c"));
        assert!(
            vpk.entries
                .keys()
                .any(|k| k.starts_with("sounds/synclock/abrams/r0/sfx_"))
        );

        // Unmodded Haze multi-gen soundevent MUST be omitted so Haze falls through to stock VPK!
        assert!(!vpk.contains("soundevents/hero/haze.vsndevts_c"));
        assert!(
            !vpk.entries
                .keys()
                .any(|k| k.starts_with("sounds/synclock/haze/"))
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
