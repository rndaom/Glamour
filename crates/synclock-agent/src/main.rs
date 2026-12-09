//! `synclock-agent` — Silent background Synclock engine launched via Steam Launch Options.
//!
//! Zero standalone app window: mounts `game/citadel/synclock/` cleanly, scans `addons/` +
//! `library/`, tails `console.log`, syncs with the Cloudflare Workers match room, and serves
//! Deadlock's Escape-menu Panorama UI over a local authenticated loopback bridge.

use std::path::PathBuf;
use std::sync::Arc;

use synclock_agent::bridge_http::start_bridge_server_with_shutdown;
use synclock_agent::config::{
    SynclockSettings, default_cache_dir, default_config_dir, room_key_for_match,
};
use synclock_agent::doctor::{
    DoctorOptions, default_citadel_dir, discover_panorama_files_dir, normalize_citadel_dir,
    run_doctor,
};
use synclock_agent::engine::SynclockEngine;
use synclock_agent::identity::{DeviceIdentity, random_session_token};
use synclock_agent::{derive_panorama_bridge_url, load_panorama_files_with_bridge};
use synclock_agent::log_tailer::{MatchLifecycleEvent, spawn_console_tailer};
use synclock_agent::sync_client::SyncClient;
use synclock_vfs::gameinfo::{install_synclock_search_path, remove_synclock_search_path};
use synclock_vrf::panorama_patch::{HOST_LAYOUT_PATH, patch_host_layout_scripts};
use synclock_vrf::vpk::VpkArchive;
use tokio::sync::{Notify, mpsc};

enum CliCommand {
    Run(CliArgs),
    Doctor(DoctorCliArgs),
}

struct DoctorCliArgs {
    json: bool,
    options: DoctorOptions,
}

struct CliArgs {
    citadel_dir: PathBuf,
    panorama_dir: Option<PathBuf>,
    server_url: Option<String>,
    bridge_url: Option<String>,
    bridge_port: u16,
    ready_file: Option<PathBuf>,
    no_mount: bool,
    keep_gameinfo: bool,
    cleanup_gameinfo: bool,
    verbose: bool,
}

struct GameInfoGuard {
    citadel_dir: PathBuf,
    restore_on_drop: bool,
}

impl Drop for GameInfoGuard {
    fn drop(&mut self) {
        if !self.restore_on_drop {
            return;
        }
        match remove_synclock_search_path(&self.citadel_dir) {
            Ok(true) => {
                eprintln!("[synclock-agent] restored gameinfo.gi (removed citadel/synclock)")
            }
            Ok(false) => {}
            Err(e) => eprintln!("[synclock-agent] warning: failed to restore gameinfo.gi: {e}"),
        }
    }
}

fn print_usage() {
    println!(
        "synclock-agent {}\n\n\
         Usage:\n\
         \x20 synclock-agent [OPTIONS]\n\
         \x20 synclock-agent doctor [DOCTOR OPTIONS]\n\n\
         Subcommands:\n\
         \x20 doctor                  Run read-only environment & installation diagnostics\n\n\
         Options:\n\
         \x20 --citadel-dir <PATH>    Path to Deadlock game/citadel directory\n\
         \x20 --panorama-dir <PATH>   Path to compiled Panorama UI dist/files directory\n\
         \x20 --server-url <URL>      Synclock sync server base URL\n\
         \x20 --bridge-url <URL>      Override HTTPS URL for Panorama bridge.html\n\
         \x20 --bridge-port <PORT>    Localhost Escape-menu bridge port (default: 38471)\n\
         \x20 --ready-file <PATH>     File written once FUSE mount & bridge are ready\n\
         \x20 --no-mount              Skip gameinfo.gi patching and FUSE mount\n\
         \x20 --keep-gameinfo         Leave Game citadel/synclock in gameinfo.gi on exit\n\
         \x20 --cleanup-gameinfo      Remove Game citadel/synclock from gameinfo.gi and exit\n\
         \x20 --verbose               Log extra diagnostics\n\
         \x20 -h, --help              Print help and exit\n\
         \x20 -V, --version           Print version and exit\n\n\
         Doctor Options:\n\
         \x20 --json                  Output diagnostic report as pretty-printed JSON\n\
         \x20 --check-network         Probe live bridge.html and sync server health (5s timeout)\n\
         \x20 --citadel <DIR>         Path to Deadlock game/citadel (or Deadlock root)\n\
         \x20 --panorama-dir <PATH>   Path to compiled Panorama UI dist/files or VPK\n\
         \x20 --bridge-url <URL>      Override bridge.html URL to probe\n\
         \x20 --server-url <URL>      Override sync server base URL to probe",
        env!("CARGO_PKG_VERSION")
    );
}

fn print_doctor_usage() {
    println!(
        "synclock-agent doctor ({})\n\n\
         Usage: synclock-agent doctor [OPTIONS]\n\n\
         Options:\n\
         \x20 --json                  Output diagnostic report as pretty-printed JSON\n\
         \x20 --check-network         Probe live bridge.html and sync server health (5s timeout)\n\
         \x20 --citadel <DIR>         Path to Deadlock game/citadel (or Deadlock root)\n\
         \x20 --citadel-dir <DIR>     Alias for --citadel\n\
         \x20 --panorama-dir <PATH>   Path to compiled Panorama UI dist/files or VPK\n\
         \x20 --bridge-url <URL>      Override bridge.html URL to probe\n\
         \x20 --server-url <URL>      Override sync server base URL to probe\n\
         \x20 -h, --help              Print help and exit",
        env!("CARGO_PKG_VERSION")
    );
}

fn next_flag_value(args: &mut impl Iterator<Item = String>, flag: &str) -> String {
    match args.next() {
        Some(v) => v,
        None => {
            eprintln!("Missing value for {flag}\nRun 'synclock-agent doctor --help' for usage.");
            std::process::exit(2);
        }
    }
}

fn parse_doctor_args(args: &mut impl Iterator<Item = String>) -> DoctorCliArgs {
    let mut json = false;
    let mut options = DoctorOptions::default();

    while let Some(arg) = args.next() {
        if let Some(v) = arg
            .strip_prefix("--citadel=")
            .or_else(|| arg.strip_prefix("--citadel-dir="))
        {
            options.citadel_dir = PathBuf::from(v);
            continue;
        }
        if let Some(v) = arg.strip_prefix("--panorama-dir=") {
            options.panorama_dir = Some(PathBuf::from(v));
            continue;
        }
        if let Some(v) = arg.strip_prefix("--bridge-url=") {
            options.bridge_url = Some(v.to_string());
            continue;
        }
        if let Some(v) = arg.strip_prefix("--server-url=") {
            options.server_url = Some(v.to_string());
            continue;
        }

        match arg.as_str() {
            "-h" | "--help" => {
                print_doctor_usage();
                std::process::exit(0);
            }
            "--json" => json = true,
            "--check-network" => options.check_network = true,
            "--citadel" | "--citadel-dir" => {
                options.citadel_dir = PathBuf::from(next_flag_value(args, &arg));
            }
            "--panorama-dir" => {
                options.panorama_dir = Some(PathBuf::from(next_flag_value(args, &arg)));
            }
            "--bridge-url" => {
                options.bridge_url = Some(next_flag_value(args, &arg));
            }
            "--server-url" => {
                options.server_url = Some(next_flag_value(args, &arg));
            }
            other => {
                eprintln!(
                    "Unknown doctor argument: {other}\nRun 'synclock-agent doctor --help' for usage."
                );
                std::process::exit(2);
            }
        }
    }

    DoctorCliArgs { json, options }
}

fn parse_args() -> CliCommand {
    let mut args = std::env::args().skip(1).peekable();
    if args.peek().map(String::as_str) == Some("doctor") {
        let _ = args.next();
        return CliCommand::Doctor(parse_doctor_args(&mut args));
    }

    let mut citadel_dir = std::env::var("DEADLOCK_CITADEL_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default_citadel_dir);
    let mut panorama_dir = None;
    let mut server_url = std::env::var("SYNCLOCK_SERVER_URL").ok();
    let mut bridge_url = std::env::var("SYNCLOCK_BRIDGE_URL").ok();
    let mut bridge_port: u16 = 38471;
    let mut ready_file = None;
    let mut no_mount = false;
    let mut keep_gameinfo = false;
    let mut cleanup_gameinfo = false;
    let mut verbose = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_usage();
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("synclock-agent {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "--citadel-dir" => {
                if let Some(v) = args.next() {
                    citadel_dir = PathBuf::from(v);
                }
            }
            "--panorama-dir" => {
                if let Some(v) = args.next() {
                    panorama_dir = Some(PathBuf::from(v));
                }
            }
            "--server-url" => {
                if let Some(v) = args.next() {
                    server_url = Some(v);
                }
            }
            "--bridge-url" => {
                if let Some(v) = args.next() {
                    bridge_url = Some(v);
                }
            }
            "--bridge-port" => {
                if let Some(v) = args.next()
                    && let Ok(p) = v.parse()
                {
                    bridge_port = p;
                }
            }
            "--ready-file" => {
                if let Some(v) = args.next() {
                    ready_file = Some(PathBuf::from(v));
                }
            }
            "--no-mount" => no_mount = true,
            "--keep-gameinfo" => keep_gameinfo = true,
            "--cleanup-gameinfo" => cleanup_gameinfo = true,
            "--verbose" => verbose = true,
            other => {
                eprintln!("Unknown argument: {other}\nRun with --help for usage.");
                std::process::exit(2);
            }
        }
    }

    CliCommand::Run(CliArgs {
        citadel_dir: normalize_citadel_dir(citadel_dir),
        panorama_dir,
        server_url,
        bridge_url,
        bridge_port,
        ready_file,
        no_mount,
        keep_gameinfo,
        cleanup_gameinfo,
        verbose,
    })
}

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("[synclock-agent] fatal: {e}");
        std::process::exit(1);
    }
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        let mut sigint = signal(SignalKind::interrupt()).ok();
        tokio::select! {
            _ = async {
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
            _ = async {
                if let Some(ref mut s) = sigint {
                    s.recv().await;
                } else {
                    let _ = tokio::signal::ctrl_c().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let cli = match parse_args() {
        CliCommand::Doctor(doc) => {
            let report = run_doctor(&doc.options).await;
            if doc.json {
                println!("{}", report.to_json_pretty()?);
            } else {
                print!("{}", report.format_human());
            }
            std::process::exit(report.exit_code());
        }
        CliCommand::Run(cli) => cli,
    };
    if cli.cleanup_gameinfo {
        let removed = remove_synclock_search_path(&cli.citadel_dir)?;
        if removed {
            eprintln!("[synclock-agent] removed citadel/synclock from gameinfo.gi");
        }
        if let Err(e) = synclock_vfs::windows_mount::cleanup_synclock_mountpoint(&cli.citadel_dir)
        {
            eprintln!("[synclock-agent] mountpoint cleanup warning: {e}");
        }
        return Ok(());
    }

    let cfg_dir = default_config_dir();
    let cache_dir = default_cache_dir();
    let library_dir = cfg_dir.join("library");
    std::fs::create_dir_all(&library_dir)?;

    let identity = DeviceIdentity::load_or_create(&cfg_dir.join("device.key"))?;
    let token = random_session_token();

    let settings_path = cfg_dir.join("settings.json");
    let preloaded_settings = SynclockSettings::load_or_default(&settings_path);
    let effective_server_url = cli
        .server_url
        .as_deref()
        .unwrap_or(&preloaded_settings.server_url);
    let effective_bridge_url =
        derive_panorama_bridge_url(cli.bridge_url.as_deref(), effective_server_url);

    let stock_vpk = Arc::new(VpkArchive::open(cli.citadel_dir.join("pak01_dir.vpk"))?);
    let resolved_panorama_dir = cli.panorama_dir.or_else(discover_panorama_files_dir);
    let mut panorama_files = resolved_panorama_dir
        .as_deref()
        .map(|d| {
            load_panorama_files_with_bridge(
                d,
                cli.bridge_port,
                &token,
                Some(effective_bridge_url.as_str()),
            )
        })
        .unwrap_or_default();

    if panorama_files.contains_key("panorama/scripts/synclock.vjs_c")
        && !panorama_files.contains_key(HOST_LAYOUT_PATH)
    {
        match stock_vpk
            .read_entry(HOST_LAYOUT_PATH)
            .and_then(|raw| patch_host_layout_scripts(&raw))
        {
            Ok(patched) => {
                eprintln!(
                    "[synclock-agent] patched stock {} at runtime ({} bytes)",
                    HOST_LAYOUT_PATH,
                    patched.len()
                );
                panorama_files.insert(HOST_LAYOUT_PATH.to_string(), patched);
            }
            Err(e) => {
                eprintln!(
                    "[synclock-agent] warning: runtime host layout patch of {} failed: {e}",
                    HOST_LAYOUT_PATH
                );
            }
        }
    }

    let engine = SynclockEngine::initialize(
        identity,
        stock_vpk,
        &cli.citadel_dir.join("addons"),
        &library_dir,
        settings_path,
        cache_dir,
        panorama_files,
        cli.verbose,
    )?;

    if let Some(url) = cli.server_url {
        let mut s = engine.settings();
        s.server_url = url;
        let _ = s.save(&engine.config_path);
    }

    let shutdown_notify = Arc::new(Notify::new());
    let sync_client = SyncClient::new(Arc::clone(&engine));
    let (bridge_addr, _bridge_handle) = start_bridge_server_with_shutdown(
        Arc::clone(&engine),
        sync_client.clone(),
        token.clone(),
        cli.bridge_port,
        Arc::clone(&shutdown_notify),
    )
    .await?;

    // Mount virtual VPK filesystem BEFORE patching gameinfo.gi so failed startups never touch gameinfo.gi.
    // Declaring `_gameinfo_guard` after `_fuse_session` guarantees `gameinfo.gi` is restored FIRST on exit
    // before the virtual mount is unmounted.
    #[cfg(target_os = "linux")]
    let _fuse_session = if !cli.no_mount {
        let mountpoint = cli.citadel_dir.join("synclock");
        let sess = synclock_vfs::fuse_fs::SynclockFuseFs::spawn_mount(
            Arc::clone(&engine.bank),
            &mountpoint,
        )?;
        engine.set_mount_mode("fuse");
        Some(sess)
    } else {
        engine.set_mount_mode("none");
        None
    };

    #[cfg(not(target_os = "linux"))]
    let _win_mount = if !cli.no_mount {
        let session = synclock_vfs::windows_mount::WindowsMountSession::mount(
            Arc::clone(&engine.bank),
            &cli.citadel_dir,
        )?;
        match session.mode() {
            synclock_vfs::windows_mount::WindowsMountMode::LoopbackWebDav { port, unc_target } => {
                engine.set_mount_mode("webdav");
                eprintln!(
                    "[synclock-agent] mounted loopback WebDAV at {} -> {unc_target} (port={port})",
                    session.mountpoint().display()
                );
            }
            synclock_vfs::windows_mount::WindowsMountMode::DirectMaterialized => {
                engine.set_mount_mode("direct");
                let reason = session.fallback_reason().unwrap_or("direct fallback");
                eprintln!(
                    "[synclock-agent] mounted direct-file fallback at {} ({reason})",
                    session.mountpoint().display()
                );
            }
        }
        Some(session)
    } else {
        engine.set_mount_mode("none");
        None
    };

    let _gameinfo_guard = if !cli.no_mount {
        let _ = install_synclock_search_path(&cli.citadel_dir, "2026-12-08")?;
        Some(GameInfoGuard {
            citadel_dir: cli.citadel_dir.clone(),
            restore_on_drop: !cli.keep_gameinfo,
        })
    } else {
        None
    };

    if let Some(ready_path) = &cli.ready_file {
        let _ = std::fs::write(
            ready_path,
            format!("{{\"port\":{},\"token\":\"{}\"}}\n", bridge_addr.port(), token),
        );
    }

    eprintln!(
        "[synclock-agent] ready | heroes={} | bridge=http://{} | device={}",
        engine.catalog.heroes.len(),
        bridge_addr,
        &engine.identity.device_id[..12]
    );

    // Kick off background registry hash lookup & personal slice upload.
    let bg_sync = sync_client.clone();
    tokio::spawn(async move {
        bg_sync.sync_local_loadout_to_registry().await;
    });

    // Tail Deadlock's console.log for live match discovery.
    let (log_tx, mut log_rx) = mpsc::unbounded_channel();
    let _tailer = spawn_console_tailer(cli.citadel_dir.join("console.log"), log_tx);

    let mut active_match_cancel: Option<mpsc::Sender<()>> = None;

    let shutdown = wait_for_shutdown_signal();
    tokio::pin!(shutdown);

    loop {
        tokio::select! {
            _ = &mut shutdown => {
                eprintln!("[synclock-agent] shutting down cleanly...");
                break;
            }
            _ = shutdown_notify.notified() => {
                eprintln!("[synclock-agent] shutdown requested via bridge; cleaning up...");
                break;
            }
            Some(ev) = log_rx.recv() => {
                match ev {
                    MatchLifecycleEvent::MatchFound { lobby_id, match_id } => {
                        if let Some(cancel) = active_match_cancel.take() {
                            let _ = cancel.send(()).await;
                        }
                        let wait_budget = engine.on_match_found(match_id.clone());
                        let room_key = room_key_for_match(&match_id, &lobby_id);
                        let (cancel_tx, cancel_rx) = mpsc::channel(1);
                        active_match_cancel = Some(cancel_tx);
                        let sc = sync_client.clone();
                        tokio::spawn(async move {
                            sc.run_match_session(room_key, wait_budget, cancel_rx).await;
                        });
                    }
                    MatchLifecycleEvent::MatchEnded { .. } => {
                        if let Some(cancel) = active_match_cancel.take() {
                            let _ = cancel.send(()).await;
                        }
                        engine.on_match_ended();
                    }
                    MatchLifecycleEvent::ReturnedToHideout => {
                        if let Some(cancel) = active_match_cancel.take() {
                            let _ = cancel.send(()).await;
                        }
                        engine.on_match_ended();
                        engine.on_map_loading("dl_hideout");
                    }
                    MatchLifecycleEvent::MapLoading { map_name } => {
                        engine.on_map_loading(&map_name);
                    }
                    MatchLifecycleEvent::LocalServerSpawned { map_name } => {
                        engine.on_local_server_spawned(&map_name);
                    }
                    MatchLifecycleEvent::ServerConnected { is_local, .. } => {
                        engine.on_server_connected(is_local);
                    }
                    MatchLifecycleEvent::ConnectingToServer { .. } => {
                        engine.on_server_connected(false);
                    }
                    MatchLifecycleEvent::GameStateChanged { .. } => {}
                }
            }
        }
    }

    if let Some(cancel) = active_match_cancel.take() {
        let _ = cancel.send(()).await;
    }
    engine.clear_crash_sentinel();
    Ok(())
}
