//! Milestone 0 Live Deadlock Breakthrough Spike CLI.
//!
//! Proves BOTH:
//!   1. Live 3D hero skin hot-swapping via FUSE3 `direct_io` + zero-padded VPK + RERL/KV3 remapping
//!   2. Live 3D hero SFX hot-swapping mid-match via patched `soundstack_citadel_8track_parameters`
//!      reading `citadel_fake_number_of_games_played` (`0=EdEddnEddy, 1=Vanilla, 2=EdEddnEddy, 3=Vanilla`)
//!
//! Commands:
//!   synclock-spike install-gameinfo
//!   synclock-spike restore-gameinfo
//!   synclock-spike run [--start vanilla|mod|mod-r1]
//!   synclock-spike set <vanilla|mod|mod-r1|status|reads|quit>

#![cfg_attr(not(target_os = "linux"), allow(dead_code, unused_imports))]

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("synclock-spike is a Linux FUSE3 Milestone 0 diagnostic binary.");
    std::process::exit(1);
}

#[cfg(target_os = "linux")]
mod linux_spike {
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use synclock_vfs::fuse_fs::SynclockFuseFs;
use synclock_vfs::gameinfo::{
    PatchOutcome, install_synclock_search_path, remove_synclock_search_path,
};
use synclock_vfs::layout::{HeroActiveState, VirtualVpkBank};
use synclock_vrf::remap::{HeroRootPaths, RemappedHeroBundle, remap_hero_mod};
use synclock_vrf::sound_switch::{
    EIGHT_TRACK_SOUNDSTACK_PATH, HeroSoundSlotPlan, SOUND_GEN_CONVAR,
    build_convar_8track_soundstack,
};
use synclock_vrf::vpk::VpkArchive;

const DEFAULT_CITADEL_DIR: &str =
    "/mnt/fast/SteamLibrary/steamapps/common/Deadlock/game/citadel";
const DEFAULT_SWEDISH_CALICO: &str =
    "/home/random/Projects/GameDev/mods/deadlock/swedish-calico/build/pak01_dir.vpk";
const DEFAULT_ED_EDD_EDDY: &str =
    "/home/random/Projects/GameDev/mods/deadlock/ed-edd-n-eddy-sfx/dist/ed_edd_n_eddy_sfx_dir.vpk";
const CONTROL_SOCK: &str = "/tmp/synclock-spike.sock";
const BACKUP_DATE: &str = "2026-12-08";

struct PrebuiltStates {
    calico_r0: RemappedHeroBundle,
    calico_r1: RemappedHeroBundle,
    /// Multi-generation Abrams SFX map containing all 4 generations simultaneously:
    /// r0 = Ed Edd n Eddy, r1 = Vanilla, r2 = Ed Edd n Eddy, r3 = Vanilla.
    abrams_multigen_files: BTreeMap<String, Vec<u8>>,
}

pub fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("help");

    let res = match cmd {
        "install-gameinfo" => cmd_install_gameinfo(),
        "restore-gameinfo" => cmd_restore_gameinfo(),
        "run" => {
            let start = args
                .windows(2)
                .find(|w| w[0] == "--start")
                .map(|w| w[1].as_str())
                .unwrap_or("mod");
            cmd_run(start)
        }
        "set" => {
            let target = args.get(1).map(|s| s.as_str()).unwrap_or("status");
            cmd_set(target)
        }
        _ => {
            print_usage();
            Ok(())
        }
    };

    if let Err(e) = res {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn print_usage() {
    eprintln!(
        "Synclock Milestone 0 Spike\n\
         Usage:\n\
           synclock-spike install-gameinfo\n\
           synclock-spike restore-gameinfo\n\
           synclock-spike run [--start vanilla|mod|mod-r1]\n\
           synclock-spike set <vanilla|mod|mod-r1|status|reads|quit>"
    );
}

fn cmd_install_gameinfo() -> Result<(), Box<dyn std::error::Error>> {
    let citadel = Path::new(DEFAULT_CITADEL_DIR);
    match install_synclock_search_path(citadel, BACKUP_DATE)? {
        PatchOutcome::AlreadyInstalled => {
            println!("gameinfo.gi already contains 'Game citadel/synclock'.");
        }
        PatchOutcome::Installed { backup_path } => {
            println!("Installed 'Game citadel/synclock' above 'Game citadel/addons'.");
            if let Some(bak) = backup_path {
                println!("Created backup: {}", bak.display());
            }
        }
    }
    Ok(())
}

fn cmd_restore_gameinfo() -> Result<(), Box<dyn std::error::Error>> {
    let citadel = Path::new(DEFAULT_CITADEL_DIR);
    if remove_synclock_search_path(citadel)? {
        println!("Removed 'Game citadel/synclock' from gameinfo.gi.");
    } else {
        println!("'Game citadel/synclock' was not present in gameinfo.gi.");
    }
    Ok(())
}

fn cmd_set(target: &str) -> Result<(), Box<dyn std::error::Error>> {
    let mut stream = UnixStream::connect(CONTROL_SOCK).map_err(|e| {
        format!("cannot connect to {CONTROL_SOCK} (is `synclock-spike run` running?): {e}")
    })?;
    writeln!(stream, "{target}")?;
    stream.flush()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    while reader.read_line(&mut line)? > 0 {
        print!("{line}");
        line.clear();
    }
    Ok(())
}

fn apply_mode(
    bank: &VirtualVpkBank,
    states: &PrebuiltStates,
    mode: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    match mode {
        "vanilla" => {
            bank.set_hero_state("nano", HeroActiveState::vanilla())?;
            Ok("Switched Calico -> VANILLA (Abrams SFX remains live-switchable via ConVar r0/r1/r2/r3)".into())
        }
        "mod" | "mod-r0" => {
            bank.set_hero_state(
                "nano",
                HeroActiveState::from_bundle("swedish-calico@r0", 0, &states.calico_r0),
            )?;
            bank.set_hero_state(
                "abrams",
                HeroActiveState::from_files(
                    "multigen(r0=EdEddnEddy,r1=Vanilla,r2=EdEddnEddy,r3=Vanilla)",
                    0,
                    states.abrams_multigen_files.clone(),
                ),
            )?;
            Ok(format!(
                "Switched Calico -> swedish-calico@r0; Abrams SFX ready for live ConVar switch (`{SOUND_GEN_CONVAR} 0/1/2/3`)"
            ))
        }
        "mod-r1" => {
            bank.set_hero_state(
                "nano",
                HeroActiveState::from_bundle("swedish-calico@r1", 1, &states.calico_r1),
            )?;
            Ok("Switched Calico -> swedish-calico@r1".into())
        }
        "status" => {
            let mut out = String::from("Active virtual hero states:\n");
            for (slug, label, gen_idx, files) in bank.active_status() {
                out.push_str(&format!(
                    "  {slug}: {label} (gen=r{gen_idx}, {files} slotted files)\n"
                ));
            }
            Ok(out)
        }
        "reads" => {
            let reads = bank.recent_reads(30);
            if reads.is_empty() {
                return Ok("No Deadlock chunk reads recorded yet.\n".into());
            }
            let mut out = format!("Last {} virtual VPK reads:\n", reads.len());
            for r in reads {
                out.push_str(&format!(
                    "  {} | hero={} | state={} | {} ({}B)\n",
                    r.chunk_name, r.hero_slug, r.state_label, r.slot_path, r.payload_len
                ));
            }
            Ok(out)
        }
        other => {
            Err(format!("unknown command '{other}' (use: vanilla, mod, mod-r1, status, reads, quit)").into())
        }
    }
}

fn cmd_run(start_mode: &str) -> Result<(), Box<dyn std::error::Error>> {
    let t0 = Instant::now();
    let citadel = PathBuf::from(DEFAULT_CITADEL_DIR);
    let stock_vpk_path = citadel.join("pak01_dir.vpk");
    let mountpoint = citadel.join("synclock");

    eprintln!("Loading stock VPK index: {}", stock_vpk_path.display());
    let stock = VpkArchive::open(&stock_vpk_path)?;
    let calico_mod = VpkArchive::open(DEFAULT_SWEDISH_CALICO)?;
    let ed_mod = VpkArchive::open(DEFAULT_ED_EDD_EDDY)?;

    let calico = HeroRootPaths {
        slug: "nano".into(),
        model_vmdl_c: Some("models/heroes_staging/nano/nano_v2/nano.vmdl_c".into()),
        hero_soundevents_c: None,
        vo_soundevents_c: None,
    };
    // Abrams soundevents are emitted statically inline with multi-gen ConVar switching,
    // so pak01_002.vpk serves only the rotating r0..r3 `.vsnd_c` audio slots!
    let abrams_chunk = HeroRootPaths {
        slug: "abrams".into(),
        model_vmdl_c: None,
        hero_soundevents_c: None,
        vo_soundevents_c: None,
    };

    eprintln!("Building ConVar-driven 8track soundstack and multi-gen Abrams soundevents (r0..r3)...");
    let patched_8track = build_convar_8track_soundstack(&stock)?;
    let abrams_plan =
        HeroSoundSlotPlan::build(&stock, "abrams", "soundevents/hero/abrams.vsndevts_c", 4)?;

    let mut static_inline = BTreeMap::new();
    static_inline.insert(EIGHT_TRACK_SOUNDSTACK_PATH.to_string(), patched_8track);
    static_inline.insert(
        abrams_plan.soundevents_path_c.clone(),
        abrams_plan.compiled_soundevents.clone(),
    );

    let mut abrams_multigen_files = BTreeMap::new();
    let (r0, m0) = abrams_plan.materialize_generation(0, Some(&ed_mod))?;
    let (r1, _) = abrams_plan.materialize_generation(1, None)?;
    let (r2, _) = abrams_plan.materialize_generation(2, Some(&ed_mod))?;
    let (r3, _) = abrams_plan.materialize_generation(3, None)?;
    abrams_multigen_files.extend(r0);
    abrams_multigen_files.extend(r1);
    abrams_multigen_files.extend(r2);
    abrams_multigen_files.extend(r3);

    eprintln!("Remapping Swedish Calico (r0/r1)...");
    let states = PrebuiltStates {
        calico_r0: remap_hero_mod(&stock, &calico_mod, &calico, 0)?,
        calico_r1: remap_hero_mod(&stock, &calico_mod, &calico, 1)?,
        abrams_multigen_files,
    };
    eprintln!(
        "  Calico: {} mats, {} textures | Abrams: {} stock cues ({} EdEddnEddy overrides in r0/r2, vanilla in r1/r3) in {:.2}s",
        states.calico_r0.materials_slotted,
        states.calico_r0.textures_slotted,
        abrams_plan.stock_to_slot_stem.len(),
        m0,
        t0.elapsed().as_secs_f32()
    );

    let bank = Arc::new(VirtualVpkBank::build_with_static(
        &stock,
        &[calico, abrams_chunk],
        &static_inline,
        4,
        true,
    )?);
    let init_msg = apply_mode(&bank, &states, start_mode)?;
    eprintln!("{init_msg}");

    let _ = std::fs::remove_file(CONTROL_SOCK);
    let listener = UnixListener::bind(CONTROL_SOCK)?;
    listener.set_nonblocking(true)?;

    let session = SynclockFuseFs::spawn_mount(Arc::clone(&bank), &mountpoint)?;
    eprintln!(
        "FUSE direct_io mounted at {} (pak01_dir.vpk = {} bytes, {} chunks).",
        mountpoint.display(),
        bank.dir_vpk_bytes.len(),
        bank.chunks.len()
    );
    eprintln!(
        "Test live SFX switch inside Deadlock console (NO RESTART):\n  {SOUND_GEN_CONVAR} 0  -> Ed Edd n Eddy\n  {SOUND_GEN_CONVAR} 1  -> Vanilla\n  {SOUND_GEN_CONVAR} 2  -> Ed Edd n Eddy\n  {SOUND_GEN_CONVAR} 3  -> Vanilla"
    );

    let running = Arc::new(AtomicBool::new(true));
    let r_flag = Arc::clone(&running);
    ctrlc::set_handler(move || {
        r_flag.store(false, Ordering::SeqCst);
    })?;

    while running.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let mut reader = BufReader::new(stream.try_clone()?);
                let mut line = String::new();
                if reader.read_line(&mut line).is_ok() {
                    let cmd = line.trim();
                    if cmd == "quit" {
                        let _ = writeln!(stream, "Unmounting FUSE and exiting...");
                        running.store(false, Ordering::SeqCst);
                    } else {
                        match apply_mode(&bank, &states, cmd) {
                            Ok(msg) => {
                                eprintln!("[control] {msg}");
                                let _ = writeln!(stream, "{msg}");
                            }
                            Err(e) => {
                                let _ = writeln!(stream, "error: {e}");
                            }
                        }
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                eprintln!("[control] accept error: {e}");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    eprintln!("Unmounting {}...", mountpoint.display());
    drop(session);
    let _ = std::fs::remove_file(CONTROL_SOCK);
    Ok(())
}
}

#[cfg(target_os = "linux")]
fn main() {
    linux_spike::main();
}
