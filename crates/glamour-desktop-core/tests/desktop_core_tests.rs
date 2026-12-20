use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use glamour_desktop_core::branding::{self, DEADLOCK_APP_ID};
use glamour_desktop_core::health::{
    HealthCheckOptions, RemediationOptions, ps1_has_verbatim_prefix, run_health_check,
    run_remediation,
};
use glamour_desktop_core::installer_sync::{
    RuntimeBundlePaths, UninstallRequest, UninstallStatus, discover_bundled_resources,
    runtime_prefix_needs_sync, stamp_linux_launcher_script, stamp_windows_launcher_ps1,
    sync_installed_runtime_if_needed, sync_runtime_prefix, uninstall_one_click,
};
use glamour_desktop_core::mod_overview::{
    add_trusted_peer, apply_settings_patch_offline, clear_all_quarantined, clear_peer_cache,
    decode_vtex_c_to_png, extract_hero_portraits, get_wardrobe_overview_with_cache,
    import_vpk_to_library, remove_trusted_peer, select_hero_slot, set_hero_sharing,
    unquarantine_hash,
};
use glamour_desktop_core::runtime_status::{
    RuntimeBeacon, forward_live_command_at, get_live_runtime_status_with_beacon,
    read_live_beacon_at, read_recent_logs_from, redact_log_line,
};
use glamour_desktop_core::steam_vdf::{
    compose_launch_options, detect_chained_wrappers, discover_steam_accounts,
    discover_steam_with_root, is_glamour_configured, is_steam_running, launcher_matches_expected,
    parse_loginusers_vdf, patch_launch_options_in_vdf, patch_localconfig_file, read_launch_options,
    steam_id64_to_account_id32, strip_launch_options,
};
use glamour_desktop_core::updater::{
    ReleaseAsset, is_newer_version, parse_github_release_json, parse_semver,
    select_best_asset_for_os,
};
use glamour_desktop_core::{DoctorStatus, SettingsPatch, GlamourSettings};
use glamour_vrf::vpk::{VPK_INLINE_ARCHIVE, VpkDirSpec, build_vpk_v2_dir, crc32};
use glamour_vrf::vrf::{RESOURCE_HEADER_VERSION, VrfBlock, VrfResource};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

fn make_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "glamour_core_test_{label}_{}_{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

#[cfg(unix)]
#[test]
fn linux_launcher_accepts_only_normal_and_stop_codes() {
    let script = include_str!("../../../launcher/glamour-launch.sh");
    let start = script.find("game_exit_clean() {").unwrap();
    let (function, _) = script[start..].split_once("\n}").unwrap();
    let test = format!("{function}\n}}\nfor i in {{0..255}}; do game_exit_clean \"$i\"; echo; done");
    let output = std::process::Command::new("bash").args(["-c", &test]).output().unwrap();
    assert!(output.status.success());
    let flags = String::from_utf8(output.stdout).unwrap();
    assert_eq!(flags.lines().count(), 256);
    for (code, flag) in flags.lines().enumerate() {
        let clean = matches!(code, 0 | 130 | 137 | 143);
        assert_eq!(flag, clean.to_string(), "exit {code}");
    }
}

#[test]
fn windows_launcher_checks_signed_game_exit_codes() {
    let script = include_str!("../../../launcher/glamour-launch.ps1").replace("\r\n", "\n");
    let start = script.find("function Test-GameExitClean(").unwrap();
    let (function, _) = script[start..].split_once("\n}").unwrap();
    assert!(script.contains(r#"$cleanFlag = if (Test-GameExitClean $ExitCode) { "true" } else { "false" }"#));
    let codes = function.split_once("return @(").unwrap().1
        .trim_end().strip_suffix(") -contains $Code").unwrap()
        .split(',').map(|code| code.trim().parse::<i32>().unwrap()).collect::<Vec<_>>();
    assert_eq!(codes, [0, 130, 137, 143]);
    let mut test = format!("{function}\n}}\n");
    for code in (0_u32..=255).chain([
        0x7fffffff, 0x80000000, 0x80000003, 0xc0000005, 0xc0000409,
        0xc00000fd, 0xc0000374, 0xc000013a, 0xffffffff,
    ]) {
        let signed = code as i32;
        let clean = matches!(signed, 0 | 130 | 137 | 143);
        assert_eq!(codes.contains(&signed), clean, "exit {signed}");
        test.push_str(&format!("if ((Test-GameExitClean ({signed})) -ne ${clean}) {{ exit 1 }}\n"));
    }
    let shell = if cfg!(windows) { "powershell.exe" } else { "pwsh" };
    match std::process::Command::new(shell).args(["-NoProfile", "-Command", &test]).status() {
        Err(err) if cfg!(unix) && err.kind() == std::io::ErrorKind::NotFound => {
            assert!(function.contains("([int]$Code)"));
        }
        result => assert!(result.unwrap().success()),
    }
}

fn sample_localconfig(deadlock_block: &str) -> String {
    format!(
        "\"UserLocalConfigStore\"\n\
        {{\n\
        \t// Keep this comment intact\n\
        \t\"Broadcast\"\n\
        \t{{\n\
        \t\t\"Permissions\"\t\t\"0\"\n\
        \t}}\n\
        \t\"Software\"\n\
        \t{{\n\
        \t\t\"Valve\"\n\
        \t\t{{\n\
        \t\t\t\"Steam\"\n\
        \t\t\t{{\n\
        \t\t\t\t\"apps\"\n\
        \t\t\t\t{{\n\
        \t\t\t\t\t\"730\"\n\
        \t\t\t\t\t{{\n\
        \t\t\t\t\t\t\"LaunchOptions\"\t\t\"-novid -tickrate 128\"\n\
        \t\t\t\t\t}}\n\
        {deadlock_block}\
        \t\t\t\t}}\n\
        \t\t\t}}\n\
        \t\t}}\n\
        \t}}\n\
        }}\n"
    )
}

// ============================================================================
// 1. Steam VDF Parsing, Round-Trip Editing, Backups, loginusers & Launch Options
// ============================================================================

#[test]
fn vdf_roundtrip_preserves_formatting_comments_and_other_apps() {
    let original = sample_localconfig(
        "\t\t\t\t\t\"1422450\"\n\
         \t\t\t\t\t{\n\
         \t\t\t\t\t\t\"LastPlayed\"\t\t\"1700000123\"\n\
         \t\t\t\t\t\t\"LaunchOptions\"\t\t\"gamemoderun %command% -novid\"\n\
         \t\t\t\t\t}\n",
    );

    assert_eq!(
        read_launch_options(&original, DEADLOCK_APP_ID).unwrap(),
        Some("gamemoderun %command% -novid".into())
    );
    assert_eq!(
        read_launch_options(&original, "730").unwrap(),
        Some("-novid -tickrate 128".into())
    );

    let new_opts = "gamemoderun /home/u/.local/share/glamour/glamour-launch.sh %command% -novid";
    let patched = patch_launch_options_in_vdf(&original, DEADLOCK_APP_ID, new_opts).unwrap();

    assert!(patched.contains("// Keep this comment intact"));
    assert!(patched.contains("\"LastPlayed\"\t\t\"1700000123\""));
    assert_eq!(
        read_launch_options(&patched, DEADLOCK_APP_ID).unwrap(),
        Some(new_opts.into())
    );
    assert_eq!(
        read_launch_options(&patched, "730").unwrap(),
        Some("-novid -tickrate 128".into())
    );

    // Stripping returns exact original string.
    let stripped = strip_launch_options(new_opts);
    let restored = patch_launch_options_in_vdf(&patched, DEADLOCK_APP_ID, &stripped).unwrap();
    assert_eq!(restored, original);
}

#[test]
fn vdf_handles_empty_launch_options_and_case_insensitive_keys() {
    let raw = "\"UserLocalConfigStore\"\r\n\
        {\r\n\
        \t\"Software\"\r\n\
        \t{\r\n\
        \t\t\"Valve\"\r\n\
        \t\t{\r\n\
        \t\t\t\"Steam\"\r\n\
        \t\t\t{\r\n\
        \t\t\t\t\"Apps\"\r\n\
        \t\t\t\t{\r\n\
        \t\t\t\t\t\"1422450\"\r\n\
        \t\t\t\t\t{\r\n\
        \t\t\t\t\t\t\"launchoptions\"\t\t\"\"\r\n\
        \t\t\t\t\t}\r\n\
        \t\t\t\t}\r\n\
        \t\t\t}\r\n\
        \t\t}\r\n\
        \t}\r\n\
        }\r\n";

    assert_eq!(
        read_launch_options(raw, DEADLOCK_APP_ID).unwrap(),
        Some(String::new())
    );

    let win_opts = r#""C:\Users\Alice Smith\AppData\Local\Glamour\glamour-launch.cmd" %command% -vulkan"#;
    let patched = patch_launch_options_in_vdf(raw, DEADLOCK_APP_ID, win_opts).unwrap();
    assert!(patched.contains("\r\n"), "CRLF line endings must be preserved");
    assert!(patched.contains("\"launchoptions\""), "original key casing must be preserved");
    assert_eq!(
        read_launch_options(&patched, DEADLOCK_APP_ID).unwrap(),
        Some(win_opts.to_string())
    );
}

#[test]
fn vdf_inserts_missing_launch_options_and_missing_app_block_cleanly() {
    // Case 1: 1422450 exists without LaunchOptions.
    let no_launch = sample_localconfig(
        "\t\t\t\t\t\"1422450\"\n\
         \t\t\t\t\t{\n\
         \t\t\t\t\t\t\"LastPlayed\"\t\t\"1700000999\"\n\
         \t\t\t\t\t}\n",
    );
    assert_eq!(read_launch_options(&no_launch, DEADLOCK_APP_ID).unwrap(), None);
    let patched1 =
        patch_launch_options_in_vdf(&no_launch, DEADLOCK_APP_ID, "/opt/glamour-launch.sh %command%")
            .unwrap();
    assert_eq!(
        read_launch_options(&patched1, DEADLOCK_APP_ID).unwrap(),
        Some("/opt/glamour-launch.sh %command%".into())
    );
    assert!(patched1.contains("\"LastPlayed\"\t\t\"1700000999\""));

    // Case 2: 1422450 block completely absent.
    let no_app = sample_localconfig("");
    assert_eq!(read_launch_options(&no_app, DEADLOCK_APP_ID).unwrap(), None);
    // Setting empty when absent must be a no-op!
    assert_eq!(
        patch_launch_options_in_vdf(&no_app, DEADLOCK_APP_ID, "").unwrap(),
        no_app
    );
    let patched2 =
        patch_launch_options_in_vdf(&no_app, DEADLOCK_APP_ID, "/opt/glamour-launch.sh %command%")
            .unwrap();
    assert_eq!(
        read_launch_options(&patched2, DEADLOCK_APP_ID).unwrap(),
        Some("/opt/glamour-launch.sh %command%".into())
    );
    assert_eq!(
        read_launch_options(&patched2, "730").unwrap(),
        Some("-novid -tickrate 128".into())
    );
}

#[test]
fn vdf_escapes_quotes_and_backslashes_and_creates_atomic_backup() {
    let dir = make_temp_dir("vdf_backup");
    let vdf_path = dir.join("localconfig.vdf");
    let initial = sample_localconfig(
        "\t\t\t\t\t\"1422450\"\n\
         \t\t\t\t\t{\n\
         \t\t\t\t\t\t\"LaunchOptions\"\t\t\"\\\"C:\\\\Games\\\\sbc-launch.cmd\\\" %command% -novid\"\n\
         \t\t\t\t\t}\n",
    );
    std::fs::write(&vdf_path, &initial).unwrap();

    let prev = read_launch_options(&initial, DEADLOCK_APP_ID).unwrap().unwrap();
    assert_eq!(prev, r#""C:\Games\sbc-launch.cmd" %command% -novid"#);

    let next = compose_launch_options(
        &prev,
        Path::new(r"C:\Users\Player One\AppData\Local\Glamour\glamour-launch.cmd"),
        true,
    );
    assert_eq!(
        next,
        r#""C:\Games\sbc-launch.cmd" "C:\Users\Player One\AppData\Local\Glamour\glamour-launch.cmd" %command% -novid"#
    );

    let res = patch_localconfig_file("12345", &vdf_path, DEADLOCK_APP_ID, &next).unwrap();
    assert!(res.changed);
    let backup = res.backup_path.expect("backup must be created");
    assert!(backup.is_file());
    assert!(
        backup
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("localconfig.vdf.glamour-backup.")
    );
    assert_eq!(std::fs::read_to_string(&backup).unwrap(), initial);

    let on_disk = std::fs::read_to_string(&vdf_path).unwrap();
    assert_eq!(
        read_launch_options(&on_disk, DEADLOCK_APP_ID).unwrap(),
        Some(next.clone())
    );

    // Second identical write is a no-op with no extra backup.
    let res2 = patch_localconfig_file("12345", &vdf_path, DEADLOCK_APP_ID, &next).unwrap();
    assert!(!res2.changed);
    assert!(res2.backup_path.is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn loginusers_vdf_and_multi_account_discovery_skip_zero_and_sort_most_recent() {
    let dir = make_temp_dir("steam_accounts");
    std::fs::create_dir_all(dir.join("config")).unwrap();
    std::fs::create_dir_all(dir.join("userdata/0/config")).unwrap();
    std::fs::create_dir_all(dir.join("userdata/11111/config")).unwrap();
    std::fs::create_dir_all(dir.join("userdata/22222/config")).unwrap();

    // 76561197960265728 + 11111 = 76561197960276839
    // 76561197960265728 + 22222 = 76561197960287950
    assert_eq!(
        steam_id64_to_account_id32("76561197960276839"),
        Some("11111".into())
    );
    assert_eq!(
        steam_id64_to_account_id32("76561197960287950"),
        Some("22222".into())
    );

    let loginusers = "\"users\"\n\
        {\n\
        \t\"76561197960276839\"\n\
        \t{\n\
        \t\t\"AccountName\"\t\t\"alt_acct\"\n\
        \t\t\"PersonaName\"\t\t\"Alt \\\"Smurf\\\"\"\n\
        \t\t\"MostRecent\"\t\t\"0\"\n\
        \t\t\"Timestamp\"\t\t\"1700000100\"\n\
        \t}\n\
        \t\"76561197960287950\"\n\
        \t{\n\
        \t\t\"AccountName\"\t\t\"main_acct\"\n\
        \t\t\"PersonaName\"\t\t\"Main Player\"\n\
        \t\t\"MostRecent\"\t\t\"1\"\n\
        \t\t\"Timestamp\"\t\t\"1700000900\"\n\
        \t}\n\
        }\n";
    let parsed = parse_loginusers_vdf(loginusers);
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed["11111"].persona_name, "Alt \"Smurf\"");
    assert!(parsed["22222"].most_recent);

    std::fs::write(dir.join("config/loginusers.vdf"), loginusers).unwrap();
    std::fs::write(dir.join("userdata/0/config/localconfig.vdf"), sample_localconfig("")).unwrap();
    std::fs::write(
        dir.join("userdata/11111/config/localconfig.vdf"),
        sample_localconfig(""),
    )
    .unwrap();
    std::fs::write(
        dir.join("userdata/22222/config/localconfig.vdf"),
        sample_localconfig(
            "\t\t\t\t\t\"1422450\"\n\
             \t\t\t\t\t{\n\
             \t\t\t\t\t\t\"LaunchOptions\"\t\t\"/home/u/.local/share/glamour/glamour-launch.sh %command% -novid\"\n\
             \t\t\t\t\t}\n",
        ),
    )
    .unwrap();

    let accounts = discover_steam_accounts(&dir);
    assert_eq!(accounts.len(), 2, "userdata/0 must be skipped");
    assert_eq!(accounts[0].account_id, "22222");
    assert_eq!(accounts[0].persona_name, "Main Player");
    assert!(accounts[0].most_recent);
    assert!(accounts[0].glamour_configured);

    assert_eq!(accounts[1].account_id, "11111");
    assert_eq!(accounts[1].persona_name, "Alt \"Smurf\"");
    assert!(!accounts[1].most_recent);
    assert!(!accounts[1].glamour_configured);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn launch_options_compose_and_strip_preserve_wrappers_and_flags() {
    let lin = Path::new("/home/user/.local/share/glamour/glamour-launch.sh");
    let lin_spaces = Path::new("/home/my user/.local/share/glamour/glamour-launch.sh");
    let win = Path::new(r"C:\Users\Alice\AppData\Local\Glamour\glamour-launch.cmd");

    // Empty
    let a = compose_launch_options("", lin, false);
    assert_eq!(a, "/home/user/.local/share/glamour/glamour-launch.sh %command%");
    assert!(is_glamour_configured(&a));
    assert_eq!(strip_launch_options(&a), "");

    // Flags only
    let b = compose_launch_options("-novid -vulkan -condebug", lin, false);
    assert_eq!(
        b,
        "/home/user/.local/share/glamour/glamour-launch.sh %command% -novid -vulkan -condebug"
    );
    assert_eq!(strip_launch_options(&b), "-novid -vulkan -condebug");

    // Chained env + gamemoderun + sbc-launch + game flags
    let c = compose_launch_options(
        "MANGOHUD=1 gamemoderun /opt/sbc-launch.sh %command% -novid",
        lin,
        false,
    );
    assert_eq!(
        c,
        "MANGOHUD=1 gamemoderun /opt/sbc-launch.sh /home/user/.local/share/glamour/glamour-launch.sh %command% -novid"
    );
    assert_eq!(
        detect_chained_wrappers(&c),
        vec!["MANGOHUD=1", "gamemoderun", "sbc-launch.sh"]
    );
    // Idempotent re-compose & deduplicates accidental duplicate %command%
    assert_eq!(compose_launch_options(&c, lin, false), c);
    let dup = format!("/old/glamour-launch.sh {c} %command%");
    let cleaned = compose_launch_options(&dup, lin, false);
    assert_eq!(cleaned.matches("%command%").count(), 1);
    assert_eq!(cleaned, c);

    // Strip removes ONLY Glamour (or legacy SyncLock), keeping gamemoderun & sbc-launch & %command% & -novid!
    assert_eq!(
        strip_launch_options(&c),
        "MANGOHUD=1 gamemoderun /opt/sbc-launch.sh %command% -novid"
    );

    // Linux path with spaces gets quoted
    let d = compose_launch_options("", lin_spaces, false);
    assert_eq!(
        d,
        "\"/home/my user/.local/share/glamour/glamour-launch.sh\" %command%"
    );
    assert!(is_glamour_configured(&d));
    assert_eq!(strip_launch_options(&d), "");

    // Windows always quotes path and chains cleanly
    let e = compose_launch_options(r#""C:\Tools\sbc-launch.cmd" %command% -novid"#, win, true);
    assert_eq!(
        e,
        r#""C:\Tools\sbc-launch.cmd" "C:\Users\Alice\AppData\Local\Glamour\glamour-launch.cmd" %command% -novid"#
    );
    assert_eq!(
        strip_launch_options(&e),
        r#""C:\Tools\sbc-launch.cmd" %command% -novid"#
    );

    // Untouched when Glamour is absent
    assert_eq!(
        strip_launch_options("gamemoderun %command% -novid"),
        "gamemoderun %command% -novid"
    );
}

// ============================================================================
// 2. SemVer Comparison & GitHub Releases Asset Selection
// ============================================================================

#[test]
fn semver_parsing_and_update_comparison() {
    assert!(parse_semver("v0.1.3").is_some());
    assert!(parse_semver("V1.2.3-beta.1+abc").is_some());
    assert!(parse_semver("invalid").is_none());
    assert!(parse_semver("1.2").is_none());

    assert!(is_newer_version("0.1.3", "0.1.4"));
    assert!(is_newer_version("0.1.3", "v0.2.0"));
    assert!(is_newer_version("0.2.0-alpha.1", "0.2.0-alpha.2"));
    assert!(is_newer_version("0.2.0-alpha.2", "0.2.0-beta.1"));
    assert!(is_newer_version("0.2.0-rc.1", "0.2.0"));
    assert!(!is_newer_version("0.2.0", "0.2.0-rc.1"));
    assert!(!is_newer_version("0.2.0", "0.2.0"));
    assert!(!is_newer_version("1.0.0", "0.9.9"));
}

#[test]
fn github_release_asset_selection_for_windows_and_linux() {
    let payload = serde_json::json!({
        "tag_name": "v0.2.0",
        "name": "Glamour v0.2.0",
        "html_url": "https://github.com/rndaom/glamour/releases/tag/v0.2.0",
        "body": "Release notes here",
        "published_at": "2026-12-09T12:00:00Z",
        "assets": [
            {
                "name": "SHA256SUMS.txt",
                "browser_download_url": "https://example.invalid/SHA256SUMS.txt",
                "size": 512,
                "content_type": "text/plain"
            },
            {
                "name": "glamour-0.2.0-windows-x86_64.zip",
                "browser_download_url": "https://example.invalid/glamour.zip",
                "size": 10000
            },
            {
                "name": "Glamour_0.2.0_x64_en-US.msi",
                "browser_download_url": "https://example.invalid/glamour.msi",
                "size": 12000
            },
            {
                "name": "Glamour_0.2.0_x64-setup.exe",
                "browser_download_url": "https://example.invalid/glamour-setup.exe",
                "size": 11000
            },
            {
                "name": "glamour_0.2.0_amd64.deb",
                "browser_download_url": "https://example.invalid/glamour.deb",
                "size": 9000
            },
            {
                "name": "Glamour_0.2.0_amd64.AppImage",
                "browser_download_url": "https://example.invalid/glamour.AppImage",
                "size": 15000
            },
            {
                "name": "Glamour_0.2.0_amd64.AppImage.sig",
                "browser_download_url": "https://example.invalid/glamour.AppImage.sig",
                "size": 128
            }
        ]
    });

    let win = parse_github_release_json("0.1.3", &payload, "windows").unwrap();
    assert!(win.update_available);
    assert_eq!(win.latest_version, "0.2.0");
    assert_eq!(
        win.recommended_asset.as_ref().unwrap().name,
        "Glamour_0.2.0_x64-setup.exe"
    );
    assert_eq!(
        win.checksums_url.as_deref(),
        Some("https://example.invalid/SHA256SUMS.txt")
    );

    let lin = parse_github_release_json("0.1.3", &payload, "linux").unwrap();
    assert!(lin.update_available);
    assert_eq!(
        lin.recommended_asset.as_ref().unwrap().name,
        "Glamour_0.2.0_amd64.AppImage"
    );

    // Fallback order when primary installers are absent
    let fallback_assets = vec![
        ReleaseAsset {
            name: "glamour-0.2.0-linux-x86_64.tar.gz".into(),
            download_url: "https://example.invalid/lin.tar.gz".into(),
            size_bytes: 100,
            content_type: None,
        },
        ReleaseAsset {
            name: "glamour-0.2.0-x86_64.rpm".into(),
            download_url: "https://example.invalid/lin.rpm".into(),
            size_bytes: 100,
            content_type: None,
        },
        ReleaseAsset {
            name: "glamour-0.2.0-windows-x86_64.zip".into(),
            download_url: "https://example.invalid/win.zip".into(),
            size_bytes: 100,
            content_type: None,
        },
    ];
    assert_eq!(
        select_best_asset_for_os(&fallback_assets, "linux")
            .unwrap()
            .name,
        "glamour-0.2.0-x86_64.rpm"
    );
    assert_eq!(
        select_best_asset_for_os(&fallback_assets, "windows")
            .unwrap()
            .name,
        "glamour-0.2.0-windows-x86_64.zip"
    );
}

// ============================================================================
// 3. Installer Sync, Launcher Stamping & Uninstall Data Preservation
// ============================================================================

#[test]
fn installer_sync_stages_runtime_and_stamps_launchers_cleanly() {
    let dir = make_temp_dir("installer_sync");
    let bundle_root = dir.join("bundle");
    let pan_files = bundle_root.join("panorama/dist/files/panorama/scripts");
    std::fs::create_dir_all(&pan_files).unwrap();
    std::fs::write(pan_files.join("glamour.vjs_c"), b"fake-vjs").unwrap();
    std::fs::write(
        bundle_root.join("panorama/dist/manifest.json"),
        r#"{"clientVersion":"1234"}"#,
    )
    .unwrap();
    let fake_agent = bundle_root.join(branding::agent_binary_filename());
    std::fs::write(&fake_agent, b"#!/bin/sh\necho fake-agent\n").unwrap();

    let bundle = RuntimeBundlePaths {
        agent_bin: fake_agent,
        panorama_files_dir: bundle_root.join("panorama/dist/files"),
        panorama_manifest: Some(bundle_root.join("panorama/dist/manifest.json")),
        launcher_dir: repo_root().join("launcher"),
    };

    let prefix = dir.join("prefix");
    let config_dir = dir.join("config");
    let citadel_dir = dir.join("Deadlock/game/citadel");
    std::fs::create_dir_all(&citadel_dir).unwrap();

    let res = sync_runtime_prefix(
        &bundle,
        &prefix,
        Some(&citadel_dir),
        &config_dir,
        Some("https://custom.glamour.example"),
        Some("https://custom.glamour.example/bridge.html"),
    )
    .unwrap();

    assert!(res.agent_bin.is_file());
    assert!(res.launcher_path.is_file());
    assert!(res.library_dir.is_dir());
    assert!(res.panorama_dir.join("panorama/scripts/glamour.vjs_c").is_file());
    assert!(prefix.join("panorama/dist/manifest.json").is_file());
    assert!(prefix.join("glamour-bundle.json").is_file());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&res.launcher_path)
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "launcher must be executable on Unix");
        let launcher_txt = std::fs::read_to_string(&res.launcher_path).unwrap();
        assert!(launcher_txt.contains("INSTALLED_SERVER_URL='https://custom.glamour.example'"));
        assert!(launcher_txt.contains("INSTALLED_CITADEL_DIR='"));

        // Verify stamped bash script has valid syntax.
        let status = std::process::Command::new("bash")
            .args(["-n"])
            .arg(&res.launcher_path)
            .status()
            .unwrap();
        assert!(status.success(), "stamped glamour-launch.sh must pass bash -n");
    }

    // Also test cross-platform Windows PowerShell & Linux shell stamping directly.
    let ps1_tpl = std::fs::read_to_string(repo_root().join("launcher/glamour-launch.ps1")).unwrap();
    let ps1_stamped = stamp_windows_launcher_ps1(
        &ps1_tpl,
        Path::new(r"C:\Users\O'Brien\AppData\Local\Glamour\glamour-agent.exe"),
        Path::new(r"C:\Users\O'Brien\AppData\Local\Glamour\panorama\dist\files"),
        Some(Path::new(r"D:\SteamLibrary\steamapps\common\Deadlock\game\citadel")),
        Some(Path::new(r"C:\Users\O'Brien\AppData\Roaming\Glamour")),
        Some("https://sync.example"),
        None,
    );
    assert!(ps1_stamped.contains("$InstalledAgentBin = 'C:\\Users\\O''Brien\\AppData\\Local\\Glamour\\glamour-agent.exe'"));
    assert!(ps1_stamped.contains("$InstalledServerUrl = 'https://sync.example'"));

    let sh_tpl = std::fs::read_to_string(repo_root().join("launcher/glamour-launch.sh")).unwrap();
    let sh_stamped = stamp_linux_launcher_script(
        &sh_tpl,
        Path::new("/home/o'brien/.local/share/glamour/glamour-agent"),
        Path::new("/home/o'brien/.local/share/glamour/panorama/dist/files"),
        None,
        None,
        None,
        None,
    );
    assert!(sh_stamped.contains("INSTALLED_AGENT_BIN='/home/o'\"'\"'brien/.local/share/glamour/glamour-agent'"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn uninstall_cleans_gameinfo_and_preserves_user_library_by_default() {
    let dir = make_temp_dir("uninstall_safe");
    let prefix = dir.join("prefix");
    let config_dir = dir.join("config");
    let cache_dir = dir.join("cache");
    let citadel_dir = dir.join("citadel");
    let steam_root = dir.join("steam");
    std::fs::create_dir_all(&prefix).unwrap();
    std::fs::create_dir_all(config_dir.join("library")).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();
    std::fs::create_dir_all(&citadel_dir).unwrap();
    std::fs::create_dir_all(steam_root.join("userdata/12345/config")).unwrap();

    // Fake stock pak01_dir.vpk so citadel_dir resolves as existing.
    let vpk_bytes = build_vpk_v2_dir(&[], &[]).unwrap();
    std::fs::write(citadel_dir.join("pak01_dir.vpk"), &vpk_bytes).unwrap();
    std::fs::write(
        citadel_dir.join("gameinfo.gi"),
        "\"GameInfo\"\n{\n\tFileSystem\n\t{\n\t\tSearchPaths\n\t\t{\n\t\t\tGame\t\t\tcitadel/glamour\n\t\t\tGame\t\t\tcitadel/addons\n\t\t\tGame\t\t\tcitadel\n\t\t}\n\t}\n}\n",
    )
    .unwrap();
    std::fs::write(config_dir.join("library/my_skin.vpk"), &vpk_bytes).unwrap();
    GlamourSettings::default()
        .save(&config_dir.join("settings.json"))
        .unwrap();

    // Put an account with NO glamour launch options (so uninstall succeeds even if Steam happens
    // to be running on the developer machine!).
    std::fs::write(
        steam_root.join("userdata/12345/config/localconfig.vdf"),
        sample_localconfig(""),
    )
    .unwrap();

    let res = uninstall_one_click(UninstallRequest {
        steam_root: Some(steam_root),
        prefix: Some(prefix.clone()),
        citadel_dir: Some(citadel_dir.clone()),
        config_dir: Some(config_dir.clone()),
        cache_dir: Some(cache_dir),
        account_ids: Vec::new(),
        auto_restart_steam: false,
        relaunch_steam_after_patch: false,
        remove_runtime_prefix: true,
        purge_user_data: false,
    })
    .unwrap();

    assert_eq!(res.status, UninstallStatus::Uninstalled);
    assert!(res.gameinfo_cleaned);
    assert!(res.prefix_removed);
    assert!(!res.user_data_purged);
    assert!(!prefix.exists());
    assert!(config_dir.join("library/my_skin.vpk").is_file());
    assert!(config_dir.join("settings.json").is_file());
    let gi = std::fs::read_to_string(citadel_dir.join("gameinfo.gi")).unwrap();
    assert!(!gi.contains("citadel/glamour"));

    let _ = std::fs::remove_dir_all(&dir);
}

// ============================================================================
// 4. Runtime Status, Stale-PID Cleanup, Live Mock Bridge & Log Redaction
// ============================================================================

#[test]
fn runtime_beacon_cleans_up_stale_pid_and_keeps_live_pid() {
    let dir = make_temp_dir("beacon_stale");
    let beacon_path = dir.join("runtime.json");
    let beacon = RuntimeBeacon {
        pid: 77777,
        port: 49152,
        token: "secret-token".into(),
        started_at_epoch_s: 1_700_000_000,
        version: "0.1.3".into(),
        mount_mode: "fuse3".into(),
        citadel_dir: "/deadlock/game/citadel".into(),
        config_dir: "/home/u/.config/glamour".into(),
        server_url: "https://glamour.rndaom.com".into(),
    };
    std::fs::write(&beacon_path, serde_json::to_vec(&beacon).unwrap()).unwrap();

    // Alive predicate returns Some and leaves file intact.
    let loaded = read_live_beacon_at(&beacon_path, |pid| pid == 77777);
    assert_eq!(loaded, Some(beacon));
    assert!(beacon_path.is_file());

    // Dead predicate returns None and cleans up the stale runtime.json!
    let stale = read_live_beacon_at(&beacon_path, |_| false);
    assert!(stale.is_none());
    assert!(!beacon_path.exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn runtime_status_polls_live_bridge_and_forwards_commands() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let expected_token = "tok_live_test_9876";
    let hash = "a".repeat(64);
    let blocked = serde_json::json!({"settings":{"quarantinedHashes":[hash]}});

    let server_task = tokio::spawn(async move {
        for (step, expected_req) in [
            "GET /api/state", "POST /api/cmd", "GET /api/state", "POST /api/cmd", "GET /api/state",
        ].into_iter().enumerate() {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(req.starts_with(expected_req), "unexpected request: {req}");
            assert!(
                req.to_ascii_lowercase()
                    .contains(&format!("x-glamour-token: {expected_token}")),
                "missing X-Glamour-Token header: {req}"
            );
            if step == 3 {
                let command = serde_json::from_str::<serde_json::Value>(req.split_once("\r\n\r\n").unwrap().1).unwrap();
                assert_eq!(command["cmd"], "unquarantine_hash");
                assert_eq!(command["hash"], blocked["settings"]["quarantinedHashes"][0]);
            }
            let body = match step {
                0 => r#"{"connected":true,"matchState":{"inMatch":true,"currentMap":"street_test"}}"#.to_owned(),
                2 => blocked.to_string(),
                4 => r#"{"settings":{"quarantinedHashes":[]}}"#.to_owned(),
                _ => r#"{"ok":true}"#.to_owned(),
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        }
    });

    let dir = make_temp_dir("live_bridge");
    let beacon_path = dir.join("runtime.json");
    let beacon = RuntimeBeacon {
        pid: std::process::id(), // Guaranteed alive!
        port,
        token: expected_token.into(),
        started_at_epoch_s: 1_700_000_000,
        version: "0.1.3".into(),
        mount_mode: "fuse3".into(),
        citadel_dir: "/games/citadel".into(),
        config_dir: "/cfg".into(),
        server_url: "https://glamour.rndaom.com".into(),
    };
    std::fs::write(&beacon_path, serde_json::to_vec(&beacon).unwrap()).unwrap();

    let status = get_live_runtime_status_with_beacon(
        &beacon_path,
        true,
        true,
        "https://glamour.rndaom.com".into(),
    )
    .await;
    assert_eq!(status.state, "in_match");
    assert!(status.agent_running);
    assert_eq!(status.bridge_port, Some(port));
    assert!(status.live_snapshot.is_some());

    let forwarded = forward_live_command_at(
        &beacon_path,
        &serde_json::json!({"cmd": "rescan_library"}),
    )
    .await
    .unwrap();
    assert!(forwarded);

    let allow = serde_json::to_value(glamour_desktop_core::UiCommand::UnquarantineHash {
        hash: Some(hash),
    }).unwrap();
    assert!(forward_live_command_at(&beacon_path, &allow).await.unwrap());
    assert!(!forward_live_command_at(&beacon_path, &allow).await.unwrap());
    server_task.await.unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn log_tail_redacts_all_token_formats() {
    let dir = make_temp_dir("log_redact");
    let log_path = dir.join("glamour-agent.log");
    let content = "\
line 1: startup ok\n\
line 2: POST http://127.0.0.1:38471/api/shutdown?token=abcd1234ef56&clean=true\n\
line 3: payload {\"port\":38471,\"token\": \"supersecret999\"}\n\
line 4: header X-Glamour-Token: mytoken_xyz, Authorization: Bearer bearer_secret_777\n\
line 5: clean exit\n";
    std::fs::write(&log_path, content).unwrap();

    let lines = read_recent_logs_from(&log_path, 4);
    assert_eq!(lines.len(), 4);
    assert!(lines[0].contains("token=[REDACTED]&clean=true"));
    assert!(!lines[0].contains("abcd1234ef56"));
    assert!(lines[1].contains("\"token\": \"[REDACTED]\""));
    assert!(!lines[1].contains("supersecret999"));
    assert!(lines[2].contains("X-Glamour-Token: [REDACTED]"));
    assert!(lines[2].contains("Authorization: Bearer [REDACTED]"));
    assert!(!lines[2].contains("mytoken_xyz"));
    assert!(!lines[2].contains("bearer_secret_777"));
    assert_eq!(lines[3], "line 5: clean exit");

    assert_eq!(
        redact_log_line("GET /ws?token=deadbeef"),
        "GET /ws?token=[REDACTED]"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// ============================================================================
// 5. Wardrobe Settings Round-Trip, VPK Import Validation & Portrait Decoding
// ============================================================================

#[tokio::test]
async fn wardrobe_settings_slots_sharing_quarantine_and_cache_roundtrip() {
    let dir = make_temp_dir("wardrobe_ops");
    let config_dir = dir.join("config");
    let cache_dir = dir.join("cache");
    std::fs::create_dir_all(cache_dir.join("blobs")).unwrap();
    std::fs::create_dir_all(cache_dir.join("portraits")).unwrap();
    std::fs::write(cache_dir.join("blobs/abc.vpk"), vec![0u8; 256]).unwrap();
    std::fs::write(cache_dir.join("portraits/nano.png"), b"\x89PNG\r\n\x1a\n1234").unwrap();

    // Update settings offline
    let updated = apply_settings_patch_offline(
        &config_dir,
        &SettingsPatch {
            hide_nsfw: Some(false),
            streamer_sfw_only: Some(true),
            cache_cap_mb: Some(1024),
            ..SettingsPatch::default()
        },
    )
    .unwrap();
    assert!(!updated.hide_nsfw);
    assert!(updated.streamer_sfw_only);
    assert_eq!(updated.cache_cap_mb, 1024);

    // Select hero skin + audio slots independently
    let s1 = select_hero_slot(&config_dir, "nano", "skin", Some("nano:abc123".into()))
        .await
        .unwrap();
    assert_eq!(s1.slot, "skin");
    let s2 = select_hero_slot(&config_dir, "nano", "audio", Some("nano:sfx999".into()))
        .await
        .unwrap();
    assert_eq!(s2.slot, "audio");

    // Set hero sharing (share_mine=false, see_others=false -> prefer_local=true)
    let sh = set_hero_sharing(&config_dir, "nano", Some(false), Some(false))
        .await
        .unwrap();
    assert!(!sh.settings.is_hero_shared("nano"));
    assert!(sh.settings.prefers_local_for("nano"));

    // Quarantine + unquarantine
    let settings_path = config_dir.join("settings.json");
    let mut raw_settings = GlamourSettings::load_or_default(&settings_path);
    raw_settings.quarantined_hashes.insert("deadbeef".into());
    raw_settings.quarantined_hashes.insert("cafebabe".into());
    let now = glamour_agent::identity::unix_now_secs();
    raw_settings.quarantine_times.insert("deadbeef".into(), now);
    raw_settings.quarantine_times.insert("cafebabe".into(), now);
    raw_settings.quarantined_hashes.insert("expired".into());
    raw_settings.quarantine_times.insert("expired".into(), now - 7 * 86400);
    raw_settings.crash_strikes.insert("other".into());
    raw_settings.save(&settings_path).unwrap();

    let shown = get_wardrobe_overview_with_cache(None, &config_dir, &cache_dir).unwrap();
    assert_eq!(shown.stats.quarantined_count, 2);
    assert!(!unquarantine_hash(&config_dir, "other").unwrap());
    assert!(unquarantine_hash(&config_dir, "DEADBEEF").unwrap());
    assert!(!unquarantine_hash(&config_dir, "DEADBEEF").unwrap());
    let after = GlamourSettings::load_or_default(&settings_path);
    assert_eq!(after.quarantine_times.len(), 1);
    assert_eq!(after.quarantine_times.get("cafebabe"), Some(&now));
    assert!(after.crash_strikes.contains("other"));
    assert_eq!(clear_all_quarantined(&config_dir).unwrap(), 1);
    let cleared = GlamourSettings::load_or_default(&settings_path);
    assert!(cleared.quarantine_times.is_empty() && cleared.crash_strikes.is_empty());

    // Overview without Deadlock falls back cleanly to built-in hero roster.
    let overview = get_wardrobe_overview_with_cache(None, &config_dir, &cache_dir).unwrap();
    assert!(overview.heroes.len() >= 20);
    let calico = overview.heroes.iter().find(|h| h.slug == "nano").unwrap();
    assert_eq!(calico.display_name, "Calico");
    assert!(!calico.share_mine);
    assert!(!calico.see_others);
    assert_eq!(overview.stats.cache_bytes, 256);

    // Clear peer cache clears blobs/ while preserving portraits/
    let cleared = clear_peer_cache(Some(&cache_dir)).unwrap();
    assert_eq!(cleared.removed_files, 1);
    assert_eq!(cleared.freed_bytes, 256);
    assert!(cache_dir.join("portraits/nano.png").is_file());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_vpk_validates_extension_magic_and_avoids_overwrites() {
    let dir = make_temp_dir("vpk_import");
    let config_dir = dir.join("config");

    // 1. Reject wrong extension
    let txt = dir.join("not_a_mod.txt");
    std::fs::write(&txt, b"hello").unwrap();
    assert!(import_vpk_to_library(&config_dir, &txt).is_err());

    // 2. Reject bad VPK magic
    let bad_vpk = dir.join("corrupt.vpk");
    std::fs::write(&bad_vpk, b"NOT_A_VPK_HEADER_AT_ALL").unwrap();
    assert!(import_vpk_to_library(&config_dir, &bad_vpk).is_err());

    // 3. Accept valid VPK v2 and sanitize filename + handle collisions cleanly
    let payload = b"\"AddonInfo\"\n{\n\t\"addonTitle\" \"Demo\"\n}\n";
    let vpk_bytes = build_vpk_v2_dir(
        &[VpkDirSpec {
            path: "addoninfo.txt".into(),
            crc32: crc32(payload),
            archive_index: VPK_INLINE_ARCHIVE,
            entry_offset: 0,
            entry_length: payload.len() as u32,
        }],
        payload,
    )
    .unwrap();
    let good_vpk = dir.join("My Cool! Skin (v1).vpk");
    std::fs::write(&good_vpk, &vpk_bytes).unwrap();

    let first = import_vpk_to_library(&config_dir, &good_vpk).unwrap();
    assert!(!first.renamed);
    assert_eq!(first.file_name, "My_Cool_Skin_v1.vpk");
    assert!(first.destination_path.is_file());
    assert_eq!(first.byte_size, vpk_bytes.len() as u64);

    let second = import_vpk_to_library(&config_dir, &good_vpk).unwrap();
    assert!(second.renamed);
    assert_eq!(second.file_name, "My_Cool_Skin_v1_2.vpk");
    assert!(second.destination_path.is_file());
    assert!(first.destination_path.is_file());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn vtex_c_decoder_decodes_bgra8888_rgba8888_and_embedded_png() {
    // 1. Synthetic BGRA8888 (format 28) 2x2 VRF texture
    let mut data_blk = vec![0u8; 28];
    data_blk[0..2].copy_from_slice(&1u16.to_le_bytes()); // version
    data_blk[20..22].copy_from_slice(&2u16.to_le_bytes()); // width
    data_blk[22..24].copy_from_slice(&2u16.to_le_bytes()); // height
    data_blk[24..26].copy_from_slice(&1u16.to_le_bytes()); // depth
    data_blk[26] = 28; // BGRA8888
    data_blk[27] = 1; // mips
    // 4 BGRA pixels (blue=10, green=20, red=30, alpha=255)
    let bgra = [10u8, 20, 30, 255].repeat(4);
    let vrf_bgra = VrfResource {
        header_version: RESOURCE_HEADER_VERSION,
        resource_version: 1,
        blocks: vec![VrfBlock {
            tag: *b"DATA",
            data: data_blk.clone(),
        }],
        trailing_data: bgra,
    }
    .serialize()
    .unwrap();
    let png_bgra = decode_vtex_c_to_png(&vrf_bgra).expect("BGRA8888 must decode to PNG");
    assert!(png_bgra.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(png_bgra.windows(4).any(|w| w == b"IHDR"));
    assert!(png_bgra.windows(4).any(|w| w == b"IEND"));

    // 2. Synthetic RGBA8888 (format 4)
    data_blk[26] = 4;
    let vrf_rgba = VrfResource {
        header_version: RESOURCE_HEADER_VERSION,
        resource_version: 1,
        blocks: vec![VrfBlock {
            tag: *b"DATA",
            data: data_blk.clone(),
        }],
        trailing_data: [30u8, 20, 10, 255].repeat(4),
    }
    .serialize()
    .unwrap();
    let png_rgba = decode_vtex_c_to_png(&vrf_rgba).expect("RGBA8888 must decode to PNG");
    assert_eq!(png_bgra, png_rgba, "BGRA->RGBA swap must match direct RGBA");

    // 3. Synthetic embedded PNG inside trailing_data
    let vrf_embedded = VrfResource {
        header_version: RESOURCE_HEADER_VERSION,
        resource_version: 1,
        blocks: vec![VrfBlock {
            tag: *b"DATA",
            data: data_blk,
        }],
        trailing_data: [vec![0u8; 8], png_rgba.clone()].concat(),
    }
    .serialize()
    .unwrap();
    let extracted = decode_vtex_c_to_png(&vrf_embedded).expect("embedded PNG must extract");
    assert_eq!(extracted, png_rgba);
}

#[test]
fn real_deadlock_portrait_extraction_if_installed() {
    let Some(stock_path) = glamour_vrf::discover_stock_vpk_path() else {
        return;
    };
    let citadel_dir = stock_path.parent().unwrap();
    let cache_dir = make_temp_dir("real_portraits");
    let extracted = extract_hero_portraits(citadel_dir, &cache_dir);
    assert!(
        extracted.len() >= 20,
        "expected >= 20 decoded Deadlock portraits, got {}",
        extracted.len()
    );
    let abrams = extracted.get("atlas").expect("Abrams (atlas) portrait must decode");
    let bytes = std::fs::read(abrams).unwrap();
    assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(bytes.len() > 1000);

    // Second call uses disk cache cleanly.
    let cached = extract_hero_portraits(citadel_dir, &cache_dir);
    assert_eq!(cached.len(), extracted.len());

    let _ = std::fs::remove_dir_all(&cache_dir);
}

// ============================================================================
// 6. Unified Health Diagnostics, Redaction & Safe 1-Click Remediations
// ============================================================================

#[tokio::test]
async fn health_check_appends_desktop_checks_redacts_report_and_remediates() {
    let dir = make_temp_dir("health_check");
    let steam_root = dir.join("steam");
    let prefix = dir.join("prefix");
    let config_dir = dir.join("config");
    let cache_dir = dir.join("cache");
    let citadel_dir = dir.join("citadel");
    std::fs::create_dir_all(steam_root.join("userdata/54321/config")).unwrap();
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();
    std::fs::create_dir_all(&citadel_dir).unwrap();

    std::fs::write(
        steam_root.join("userdata/54321/config/localconfig.vdf"),
        sample_localconfig(""),
    )
    .unwrap();
    // Only an older account has the correct launcher. The last login still needs setup.
    std::fs::create_dir_all(steam_root.join("config")).unwrap();
    std::fs::write(
        steam_root.join("config/loginusers.vdf"),
        r#""users" { "76561197960320049" { "MostRecent" "1" } }"#,
    ).unwrap();
    std::fs::create_dir_all(steam_root.join("userdata/11111/config")).unwrap();
    let options = compose_launch_options("", &branding::expected_launcher_path(&prefix), cfg!(windows));
    std::fs::write(
        steam_root.join("userdata/11111/config/localconfig.vdf"),
        patch_launch_options_in_vdf(&sample_localconfig(""), DEADLOCK_APP_ID, &options).unwrap(),
    ).unwrap();
    let steam = discover_steam_with_root(Some(&steam_root), Some(&prefix), Some(&citadel_dir));
    assert!(steam.accounts[0].most_recent && !steam.accounts[0].glamour_configured);
    assert!(steam.accounts[1].glamour_configured && !steam.accounts[1].launcher_needs_update);
    assert!(!steam.launch_options_ready());
    let vpk_bytes = build_vpk_v2_dir(&[], &[]).unwrap();
    std::fs::write(citadel_dir.join("pak01_dir.vpk"), &vpk_bytes).unwrap();
    std::fs::write(
        citadel_dir.join("gameinfo.gi"),
        "\"GameInfo\"\n{\n\tFileSystem\n\t{\n\t\tSearchPaths\n\t\t{\n\t\t\tGame\t\t\tcitadel/glamour\n\t\t\tGame\t\t\tcitadel/addons\n\t\t\tGame\t\t\tcitadel\n\t\t}\n\t}\n}\n",
    )
    .unwrap();

    let mut settings = GlamourSettings::default();
    settings.quarantined_hashes.insert("0123456789abcdef".into());
    settings.save(&config_dir.join("settings.json")).unwrap();

    let report = run_health_check(HealthCheckOptions {
        check_network: false,
        steam_root: Some(steam_root.clone()),
        citadel_dir: Some(citadel_dir.clone()),
        config_dir: Some(config_dir.clone()),
        cache_dir: Some(cache_dir.clone()),
        prefix: Some(prefix.clone()),
        resource_dir: None,
        panorama_dir: None,
        server_url: None,
        bridge_url: None,
    })
    .await;

    assert!(!report.checks.iter().any(|c| matches!(c.id.as_str(), "network_server" | "network_bridge")));
    assert!(report.checks.iter().any(|c| c.id == "steam_install"));
    let launch_check = report
        .checks
        .iter()
        .find(|c| c.id == "steam_launch_options")
        .unwrap();
    assert_eq!(launch_check.status, DoctorStatus::Warn);
    assert_eq!(launch_check.fix_action.as_deref(), Some("setup_steam"));

    let bundle_check = report
        .checks
        .iter()
        .find(|c| c.id == "runtime_bundle")
        .unwrap();
    assert_eq!(bundle_check.status, DoctorStatus::Warn);
    assert_eq!(bundle_check.fix_action.as_deref(), Some("sync_bundle"));

    assert_eq!(
        report.summary.pass + report.summary.warn + report.summary.fail,
        report.summary.total
    );

    if let Ok(home) = std::env::var("HOME")
        && home.len() >= 3
    {
        assert!(
            !report.redacted_text.contains(&home),
            "redacted report must not contain raw HOME path"
        );
    }

    // Test safe remediations: repair_gameinfo & clear_quarantine.
    let gi_fix = run_remediation(
        "repair_gameinfo",
        RemediationOptions {
            citadel_dir: Some(citadel_dir.clone()),
            ..RemediationOptions::default()
        },
    )
    .unwrap();
    assert!(gi_fix.ok);
    let gi_after = std::fs::read_to_string(citadel_dir.join("gameinfo.gi")).unwrap();
    assert!(!gi_after.contains("citadel/glamour"));

    let q_fix = run_remediation(
        "clear_quarantine",
        RemediationOptions {
            config_dir: Some(config_dir.clone()),
            ..RemediationOptions::default()
        },
    )
    .unwrap();
    assert!(q_fix.ok);
    assert!(
        GlamourSettings::load_or_default(&config_dir.join("settings.json"))
            .quarantined_hashes
            .is_empty()
    );

    // Silence unused import warning for is_steam_running smoke check.
    let _ = is_steam_running();

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn legacy_synclock_and_glamor_launchers_upgrade_and_strip_cleanly() {
    let legacy_chained =
        "/home/u/.local/bin/sbc-launch /home/u/.local/share/synclock/synclock-launch.sh %command% -condebug";
    assert!(is_glamour_configured(legacy_chained));

    let upgraded = compose_launch_options(
        legacy_chained,
        Path::new("/home/u/.local/share/glamour/glamour-launch.sh"),
        false,
    );
    assert_eq!(
        upgraded,
        "/home/u/.local/bin/sbc-launch /home/u/.local/share/glamour/glamour-launch.sh %command% -condebug"
    );

    let stripped = strip_launch_options(legacy_chained);
    assert_eq!(stripped, "/home/u/.local/bin/sbc-launch %command% -condebug");

    let glamor_only = "/home/u/.local/share/glamor/glamor-launch.sh %command%";
    assert!(is_glamour_configured(glamor_only));
    assert_eq!(strip_launch_options(glamor_only), "");

    assert_eq!(
        redact_log_line("X-Synclock-Token: supersecret123 X-Glamour-Token: othersecret456"),
        "X-Synclock-Token: [REDACTED] X-Glamour-Token: [REDACTED]"
    );
}

#[test]
fn packaged_tauri_resource_dir_preserves_nested_runtime_layout() {
    let dir = make_temp_dir("tauri_resource_layout");
    let res_dir = dir.join("Glamour.AppDir/usr/lib/Glamour");
    let runtime = res_dir.join("runtime");
    let pan_scripts = runtime.join("panorama/dist/files/panorama/scripts");
    let launcher_dir = runtime.join("launcher");
    std::fs::create_dir_all(&pan_scripts).unwrap();
    std::fs::create_dir_all(&launcher_dir).unwrap();

    let agent_path = runtime.join(branding::agent_binary_filename());
    std::fs::write(&agent_path, b"fake-agent").unwrap();
    std::fs::write(pan_scripts.join("glamour.vjs_c"), b"fake-vjs").unwrap();
    std::fs::write(
        runtime.join("panorama/dist/manifest.json"),
        r#"{"clientVersion":"6899"}"#,
    )
    .unwrap();
    #[cfg(target_os = "windows")]
    {
        std::fs::write(launcher_dir.join("glamour-launch.cmd"), b"@echo off\r\n").unwrap();
        std::fs::write(launcher_dir.join("glamour-launch.ps1"), b"param()\r\n").unwrap();
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::fs::write(launcher_dir.join("glamour-launch.sh"), b"#!/bin/sh\n").unwrap();
    }

    // Both resource_dir (`.../usr/lib/Glamour`) and its `runtime` child must resolve directly
    // into the packaged tree (never falling back to a dev checkout).
    for probe in [res_dir.as_path(), runtime.as_path()] {
        let found = discover_bundled_resources(Some(probe)).unwrap();
        assert_eq!(found.agent_bin, agent_path);
        assert_eq!(found.panorama_files_dir, runtime.join("panorama/dist/files"));
        assert_eq!(
            found.panorama_manifest.as_deref(),
            Some(runtime.join("panorama/dist/manifest.json").as_path())
        );
        assert_eq!(found.launcher_dir, launcher_dir);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn steam_discovery_flags_legacy_or_stale_launcher_paths_for_update() {
    let dir = make_temp_dir("steam_stale_launcher");
    let steam_root = dir.join("steam");
    let prefix = dir.join("prefix");
    let expected = branding::expected_launcher_path(&prefix);
    std::fs::create_dir_all(steam_root.join("userdata/11111/config")).unwrap();
    std::fs::create_dir_all(steam_root.join("userdata/22222/config")).unwrap();

    let legacy_opts =
        "/opt/sbc-launch /old/synclock/launcher/synclock-launch.sh %command% -condebug";
    let current_opts = compose_launch_options("", &expected, cfg!(target_os = "windows"));
    let escaped_current = current_opts.replace('\\', "\\\\").replace('"', "\\\"");

    std::fs::write(
        steam_root.join("userdata/11111/config/localconfig.vdf"),
        sample_localconfig(&format!(
            "\t\t\t\t\t\"1422450\"\n\
             \t\t\t\t\t{{\n\
             \t\t\t\t\t\t\"LaunchOptions\"\t\t\"{legacy_opts}\"\n\
             \t\t\t\t\t}}\n"
        )),
    )
    .unwrap();
    std::fs::write(
        steam_root.join("userdata/22222/config/localconfig.vdf"),
        sample_localconfig(&format!(
            "\t\t\t\t\t\"1422450\"\n\
             \t\t\t\t\t{{\n\
             \t\t\t\t\t\t\"LaunchOptions\"\t\t\"{escaped_current}\"\n\
             \t\t\t\t\t}}\n"
        )),
    )
    .unwrap();

    let disc = discover_steam_with_root(Some(&steam_root), Some(&prefix), None);
    let legacy = disc.accounts.iter().find(|a| a.account_id == "11111").unwrap();
    assert!(legacy.glamour_configured);
    assert!(
        legacy.launcher_needs_update,
        "legacy synclock launcher path must be flagged as needing update"
    );

    let current = disc.accounts.iter().find(|a| a.account_id == "22222").unwrap();
    assert!(current.glamour_configured);
    assert!(
        !current.launcher_needs_update,
        "canonical launcher path must not be flagged as needing update"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn windows_verbatim_prefix_is_stripped_repaired_and_never_written_to_vdf_or_ps1() {
    // 1. Direct helper cases: drive paths, UNC paths, volume GUIDs, device paths, Unix paths.
    assert_eq!(
        branding::strip_windows_verbatim_str(r"\\?\C:\Users\steam\AppData\Local\Glamour"),
        r"C:\Users\steam\AppData\Local\Glamour"
    );
    assert_eq!(
        branding::strip_windows_verbatim_str(r"\\?\UNC\fileserver\share\Glamour"),
        r"\\fileserver\share\Glamour"
    );
    assert_eq!(
        branding::strip_windows_verbatim_str(r"\\?\unc\fileserver\share\Glamour"),
        r"\\fileserver\share\Glamour"
    );
    assert_eq!(
        branding::strip_windows_verbatim_str(r"\\?\Volume{1234}\foo"),
        r"\\?\Volume{1234}\foo"
    );
    assert_eq!(
        branding::strip_windows_verbatim_str(r"\\.\pipe\glamour"),
        r"\\.\pipe\glamour"
    );
    assert_eq!(
        branding::strip_windows_verbatim_str("/home/user/.local/share/glamour"),
        "/home/user/.local/share/glamour"
    );

    let expected_win = Path::new(r"C:\Users\steam\AppData\Local\Glamour\glamour-launch.cmd");
    let verbatim_win = Path::new(r"\\?\C:\Users\steam\AppData\Local\Glamour\glamour-launch.cmd");

    // 2. Broken v0.2.1 Steam Launch Options (both `\\?\` and `\?\` chained after sbc-launch.cmd)
    //    must be recognized as Glamour, flagged for update (`launcher_matches_expected == false`),
    //    and rewritten cleanly without `\\?\`.
    let sbc = r#""C:\Program Files (x86)\Steam\steamapps\common\Deadlock\game\citadel\addons\sbc-launch.cmd""#;
    for broken_glamour in [
        r#""\\?\C:\Users\steam\AppData\Local\Glamour\glamour-launch.cmd""#,
        r#""\?\C:\Users\steam\AppData\Local\Glamour\glamour-launch.cmd""#,
    ] {
        let broken_opts = format!("{sbc} {broken_glamour} %command%");
        assert!(is_glamour_configured(&broken_opts));
        assert!(
            !launcher_matches_expected(&broken_opts, expected_win),
            "broken verbatim launch options must fail exact match so Update is offered: {broken_opts}"
        );
        assert!(
            !launcher_matches_expected(&broken_opts, verbatim_win),
            "even if expected_launcher had a verbatim prefix, broken LaunchOptions must fail match"
        );

        // Even if a caller passes a verbatim `\\?\` launcher path into compose_launch_options,
        // the emitted Steam Launch Options must be completely clean.
        let repaired = compose_launch_options(&broken_opts, verbatim_win, true);
        assert_eq!(
            repaired,
            format!(
                r#"{sbc} "C:\Users\steam\AppData\Local\Glamour\glamour-launch.cmd" %command%"#
            )
        );
        assert!(!repaired.contains(r"\\?\"));
        assert!(launcher_matches_expected(&repaired, expected_win));

        // Round-trip through localconfig.vdf must preserve single backslashes and quotes verbatim
        // (including paths whose segments start with n/r/t).
        let vdf = sample_localconfig("");
        let patched = patch_launch_options_in_vdf(&vdf, DEADLOCK_APP_ID, &repaired).unwrap();
        assert_eq!(
            read_launch_options(&patched, DEADLOCK_APP_ID).unwrap(),
            Some(repaired.clone())
        );

        // Stripping removes only the broken Glamour token, leaving sbc-launch.cmd intact.
        assert_eq!(strip_launch_options(&broken_opts), format!("{sbc} %command%"));
    }

    // Also verify VDF round-trip with usernames starting with n/r/t (no accidental \n/\r/\t unescaping).
    let nrt_opts = compose_launch_options(
        "",
        Path::new(r"\\?\C:\Users\nick\AppData\Local\Glamour\glamour-launch.cmd"),
        true,
    );
    assert_eq!(
        nrt_opts,
        r#""C:\Users\nick\AppData\Local\Glamour\glamour-launch.cmd" %command%"#
    );
    let patched_nrt =
        patch_launch_options_in_vdf(&sample_localconfig(""), DEADLOCK_APP_ID, &nrt_opts).unwrap();
    assert_eq!(
        read_launch_options(&patched_nrt, DEADLOCK_APP_ID).unwrap(),
        Some(nrt_opts)
    );

    // 3. Stamping glamour-launch.ps1 strips `\\?\` from all paths and passes ps1_has_verbatim_prefix.
    let ps1_tpl = std::fs::read_to_string(repo_root().join("launcher/glamour-launch.ps1")).unwrap();
    assert!(!ps1_has_verbatim_prefix(&ps1_tpl));
    let ps1_stamped = stamp_windows_launcher_ps1(
        &ps1_tpl,
        Path::new(r"\\?\C:\Users\steam\AppData\Local\Glamour\glamour-agent.exe"),
        Path::new(r"\\?\C:\Users\steam\AppData\Local\Glamour\panorama\dist\files"),
        Some(Path::new(r"\\?\C:\Program Files (x86)\Steam\steamapps\common\Deadlock\game\citadel")),
        Some(Path::new(r"\\?\C:\Users\steam\AppData\Roaming\Glamour")),
        None,
        None,
    );
    assert!(
        ps1_stamped.contains(
            "$InstalledAgentBin = 'C:\\Users\\steam\\AppData\\Local\\Glamour\\glamour-agent.exe'"
        )
    );
    assert!(
        ps1_stamped.contains(
            "$InstalledPanoramaDir = 'C:\\Users\\steam\\AppData\\Local\\Glamour\\panorama\\dist\\files'"
        )
    );
    assert!(
        ps1_stamped.contains(
            "$InstalledCitadelDir = 'C:\\Program Files (x86)\\Steam\\steamapps\\common\\Deadlock\\game\\citadel'"
        )
    );
    assert!(
        ps1_stamped.contains(
            "$InstalledConfigDir = 'C:\\Users\\steam\\AppData\\Roaming\\Glamour'"
        )
    );
    assert!(!ps1_has_verbatim_prefix(&ps1_stamped));

    // Confirm ps1_has_verbatim_prefix detects a legacy broken v0.2.1 glamour-launch.ps1.
    let broken_ps1 = ps1_tpl.replace(
        "$InstalledAgentBin = \"\"",
        r"$InstalledAgentBin = '\\?\C:\Users\steam\AppData\Local\Glamour\glamour-agent.exe'",
    );
    assert!(ps1_has_verbatim_prefix(&broken_ps1));
}

#[tokio::test]
async fn runtime_bundle_detects_stale_panorama_and_auto_syncs_installed_prefix() {
    let dir = make_temp_dir("runtime_drift");
    let res_dir = dir.join("resources");
    let prefix = dir.join("prefix");
    let config_dir = dir.join("config");
    let cache_dir = dir.join("cache");
    std::fs::create_dir_all(res_dir.join("panorama/dist/files/panorama/styles")).unwrap();
    std::fs::create_dir_all(res_dir.join("launcher")).unwrap();
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();

    let agent_name = branding::agent_binary_filename();
    std::fs::write(res_dir.join(agent_name), b"agent-v1").unwrap();
    std::fs::write(
        res_dir.join("panorama/dist/files/panorama/styles/glamour_drawer.vcss_c"),
        b"css-v1",
    )
    .unwrap();
    std::fs::write(res_dir.join("panorama/dist/manifest.json"), b"{\"version\":\"0.2.6\",\"rev\":1}").unwrap();
    std::fs::write(
        res_dir.join("launcher/glamour-launch.sh"),
        "#!/usr/bin/env bash\nINSTALLED_AGENT_BIN=\"\"\nINSTALLED_PANORAMA_DIR=\"\"\n",
    )
    .unwrap();
    std::fs::write(res_dir.join("launcher/glamour-launch.cmd"), "@echo off\r\n").unwrap();
    std::fs::write(
        res_dir.join("launcher/glamour-launch.ps1"),
        "$InstalledAgentBin = \"\"\r\n$InstalledPanoramaDir = \"\"\r\n",
    )
    .unwrap();

    // Never auto-sync before Glamour has been installed into prefix.
    assert!(
        sync_installed_runtime_if_needed(Some(&res_dir), Some(&prefix), Some(&config_dir))
            .unwrap()
            .is_none()
    );
    assert!(!prefix.exists());

    // Initial install syncs cleanly and matches bundle.
    let bundle = discover_bundled_resources(Some(&res_dir)).unwrap();
    sync_runtime_prefix(&bundle, &prefix, None, &config_dir, None, None).unwrap();
    assert!(!runtime_prefix_needs_sync(&prefix, &bundle));

    // Update Panorama CSS in the bundled resources without bumping APP_VERSION.
    std::fs::write(
        res_dir.join("panorama/dist/files/panorama/styles/glamour_drawer.vcss_c"),
        b"css-v2-cel-shaded",
    )
    .unwrap();
    std::fs::write(res_dir.join("panorama/dist/manifest.json"), b"{\"version\":\"0.2.6\",\"rev\":2}").unwrap();
    assert!(runtime_prefix_needs_sync(&prefix, &bundle));

    // Health check detects content drift against resource_dir even when glamour-bundle.json matches APP_VERSION.
    let report = run_health_check(HealthCheckOptions {
        check_network: false,
        steam_root: Some(dir.join("no-steam")),
        citadel_dir: Some(dir.join("no-citadel")),
        config_dir: Some(config_dir.clone()),
        cache_dir: Some(cache_dir.clone()),
        prefix: Some(prefix.clone()),
        resource_dir: Some(res_dir.clone()),
        panorama_dir: None,
        server_url: None,
        bridge_url: None,
    })
    .await;
    let bundle_check = report
        .checks
        .iter()
        .find(|c| c.id == "runtime_bundle")
        .unwrap();
    assert_eq!(bundle_check.status, DoctorStatus::Warn);
    assert_eq!(bundle_check.fix_action.as_deref(), Some("sync_bundle"));

    // Startup auto-sync refreshes the installed prefix atomically.
    let synced = sync_installed_runtime_if_needed(Some(&res_dir), Some(&prefix), Some(&config_dir))
        .unwrap()
        .expect("installed prefix with stale Panorama UI must auto-sync");
    assert!(synced.files_copied >= 1);
    assert!(!runtime_prefix_needs_sync(&prefix, &bundle));
    assert_eq!(
        std::fs::read(prefix.join("panorama/dist/files/panorama/styles/glamour_drawer.vcss_c"))
            .unwrap(),
        b"css-v2-cel-shaded"
    );

    // Second auto-sync is a fast no-op.
    assert!(
        sync_installed_runtime_if_needed(Some(&res_dir), Some(&prefix), Some(&config_dir))
            .unwrap()
            .is_none()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn add_and_remove_trusted_peer_validates_friend_code_and_persists_names() {
    let dir = make_temp_dir("trusted_friends");
    let config_dir = dir.join("config");

    // 1. Reject malformed friend codes.
    assert!(add_trusted_peer(&config_dir, "", Some("Alice")).await.is_err());
    assert!(add_trusted_peer(&config_dir, "too_short", Some("Alice")).await.is_err());
    assert!(add_trusted_peer(&config_dir, &"z".repeat(64), Some("Alice")).await.is_err());
    assert!(add_trusted_peer(&config_dir, &"a".repeat(63), Some("Alice")).await.is_err());
    assert!(add_trusted_peer(&config_dir, &"a".repeat(65), Some("Alice")).await.is_err());

    // Pre-populate hidden_peers to verify add_trusted_peer does NOT unhide them.
    let friend_code_upper = "AbCdEf0123456789".repeat(4);
    let friend_code_lower = friend_code_upper.to_ascii_lowercase();
    let settings_path = config_dir.join("settings.json");
    let mut init = GlamourSettings::default();
    init.hidden_peers.insert(friend_code_lower.clone());
    init.save(&settings_path).unwrap();

    // 2. Add valid friend code with mixed case, whitespace, control chars, and >32-char nickname.
    let added = add_trusted_peer(
        &config_dir,
        &format!("  {friend_code_upper}\n"),
        Some("  \x07DuoPartnerWithAReallyLongNicknameExceeding32Chars  "),
    )
    .await
    .unwrap();
    assert!(!added.forwarded_live, "temporary profiles must not change live trust");
    assert!(added.settings.trusted_peers.contains(&friend_code_lower));
    assert!(added.settings.hidden_peers.contains(&friend_code_lower));
    assert_eq!(
        added
            .settings
            .trusted_peer_names
            .get(&friend_code_lower)
            .map(String::as_str),
        Some("DuoPartnerWithAReallyLongNicknam")
    );

    // Reload from disk to confirm persistence.
    let reloaded = GlamourSettings::load_or_default(&settings_path);
    assert!(reloaded.trusted_peers.contains(&friend_code_lower));
    assert_eq!(
        reloaded
            .trusted_peer_names
            .get(&friend_code_lower)
            .map(String::as_str),
        Some("DuoPartnerWithAReallyLongNicknam")
    );

    // 3. Removing trusted peer cleans up BOTH `trusted_peers` AND `trusted_peer_names`.
    assert!(remove_trusted_peer(&config_dir, &friend_code_upper).await.unwrap());
    let after_remove = GlamourSettings::load_or_default(&settings_path);
    assert!(!after_remove.trusted_peers.contains(&friend_code_lower));
    assert!(!after_remove.trusted_peer_names.contains_key(&friend_code_lower));
    assert!(!remove_trusted_peer(&config_dir, &friend_code_lower).await.unwrap());

    // 4. Granular stranger patches persist independently and sync legacy `allow_stranger_uploads`.
    let patch_audio = apply_settings_patch_offline(
        &config_dir,
        &SettingsPatch {
            allow_stranger_custom_audio: Some(true),
            ..SettingsPatch::default()
        },
    )
    .unwrap();
    assert!(!patch_audio.allow_stranger_custom_skins);
    assert!(patch_audio.allow_stranger_custom_audio);
    assert!(!patch_audio.allow_stranger_uploads);

    let patch_skins = apply_settings_patch_offline(
        &config_dir,
        &SettingsPatch {
            allow_stranger_custom_skins: Some(true),
            ..SettingsPatch::default()
        },
    )
    .unwrap();
    assert!(patch_skins.allow_stranger_custom_skins);
    assert!(patch_skins.allow_stranger_custom_audio);
    assert!(patch_skins.allow_stranger_uploads);

    // 5. server_url patch persists cleanly through apply_settings_patch_offline.
    let patch_url = apply_settings_patch_offline(
        &config_dir,
        &SettingsPatch {
            server_url: Some("http://127.0.0.1:9999/".into()),
            ..SettingsPatch::default()
        },
    )
    .unwrap();
    assert_eq!(patch_url.server_url, "http://127.0.0.1:9999");

    // 6. clear_peer_cache removes both blobs/ and derived/ pointers while preserving portraits/.
    let cache_dir = dir.join("cache");
    std::fs::create_dir_all(cache_dir.join("blobs")).unwrap();
    std::fs::create_dir_all(cache_dir.join("derived")).unwrap();
    std::fs::create_dir_all(cache_dir.join("portraits")).unwrap();
    std::fs::write(cache_dir.join("blobs").join("peer.vpk"), b"vpkdata").unwrap();
    std::fs::write(
        cache_dir.join("derived").join("abc_atlas.sha256"),
        b"0123456789abcdef",
    )
    .unwrap();
    std::fs::write(cache_dir.join("portraits").join("atlas.png"), b"png").unwrap();

    let cleared = clear_peer_cache(Some(&cache_dir)).unwrap();
    assert_eq!(cleared.removed_files, 2);
    assert!(!cache_dir.join("blobs").join("peer.vpk").exists());
    assert!(!cache_dir.join("derived").join("abc_atlas.sha256").exists());
    assert!(cache_dir.join("portraits").join("atlas.png").exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn round2_desktop_core_sync_no_server_stamp_multichunk_vpk_import_and_quote_unescape() {
    let dir = make_temp_dir("round2_desktop_core");

    // 1. sync_installed_runtime_if_needed must NOT stamp settings.json's server_url into launcher scripts!
    let res_dir = dir.join("resources");
    let prefix = dir.join("prefix");
    let config_dir = dir.join("config");
    std::fs::create_dir_all(res_dir.join("panorama/dist/files/panorama/styles")).unwrap();
    std::fs::create_dir_all(res_dir.join("launcher")).unwrap();
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(res_dir.join(branding::agent_binary_filename()), b"agent-v1").unwrap();
    std::fs::write(
        res_dir.join("panorama/dist/files/panorama/styles/glamour_drawer.vcss_c"),
        b"css-v1",
    )
    .unwrap();
    std::fs::write(res_dir.join("panorama/dist/manifest.json"), b"{\"rev\":1}").unwrap();
    std::fs::write(
        res_dir.join("launcher/glamour-launch.sh"),
        "#!/usr/bin/env bash\nINSTALLED_AGENT_BIN=\"\"\nINSTALLED_SERVER_URL=\"\"\n",
    )
    .unwrap();
    std::fs::write(res_dir.join("launcher/glamour-launch.cmd"), "@echo off\r\n").unwrap();
    std::fs::write(
        res_dir.join("launcher/glamour-launch.ps1"),
        "$InstalledAgentBin = \"\"\r\n$InstalledServerUrl = \"\"\r\n",
    )
    .unwrap();
    let custom_settings = GlamourSettings {
        server_url: "https://custom.relay.example".into(),
        ..Default::default()
    };
    custom_settings.save(&config_dir.join("settings.json")).unwrap();

    let bundle = discover_bundled_resources(Some(&res_dir)).unwrap();
    sync_runtime_prefix(&bundle, &prefix, None, &config_dir, None, None).unwrap();
    std::fs::write(
        res_dir.join("panorama/dist/files/panorama/styles/glamour_drawer.vcss_c"),
        b"css-v2",
    )
    .unwrap();
    let synced = sync_installed_runtime_if_needed(Some(&res_dir), Some(&prefix), Some(&config_dir))
        .unwrap()
        .expect("must auto-sync on drift");
    assert!(synced.files_copied >= 1);
    let script = if cfg!(windows) { "glamour-launch.ps1" } else { "glamour-launch.sh" };
    let launcher = std::fs::read_to_string(prefix.join(script)).unwrap();
    assert!(
        !launcher.contains("custom.relay.example"),
        "auto-sync must not stamp settings.json server_url into launcher script: {launcher}"
    );

    // 2. Multi-chunk *_dir.vpk import: rejects missing sibling chunk, copies chunks atomically,
    //    and preserves `_dir.vpk` suffix (`pack_2_dir.vpk` + `pack_2_000.vpk`) on collision!
    let src_dir = dir.join("src_vpks");
    let lib_dir = dir.join("library");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&lib_dir).unwrap();
    let ext_payload = b"CHUNK_ZERO_PAYLOAD";
    let dir_bytes = build_vpk_v2_dir(
        &[VpkDirSpec {
            path: "models/heroes/nano/test.vmdl_c".into(),
            crc32: crc32(ext_payload),
            archive_index: 0,
            entry_offset: 0,
            entry_length: ext_payload.len() as u32,
        }],
        &[],
    )
    .unwrap();
    let src_dir_vpk = src_dir.join("skinpack_dir.vpk");
    let src_chunk0 = src_dir.join("skinpack_000.vpk");
    std::fs::write(&src_dir_vpk, &dir_bytes).unwrap();

    // Missing sibling chunk 000 must be rejected instead of importing a broken dir VPK.
    assert!(
        import_vpk_to_library(&lib_dir, &src_dir_vpk).is_err(),
        "importing multi-chunk *_dir.vpk without sibling *_000.vpk must fail"
    );
    assert!(!lib_dir.join("library/skinpack_dir.vpk").exists());

    // Add sibling chunk 000 -> first import copies both skinpack_dir.vpk + skinpack_000.vpk.
    std::fs::write(&src_chunk0, ext_payload).unwrap();
    let first = import_vpk_to_library(&lib_dir, &src_dir_vpk).unwrap();
    assert_eq!(first.file_name, "skinpack_dir.vpk");
    assert_eq!(
        std::fs::read(lib_dir.join("library/skinpack_000.vpk")).unwrap(),
        ext_payload
    );

    // Second import collides -> preserves `_dir.vpk` suffix (`skinpack_2_dir.vpk` + `skinpack_2_000.vpk`)!
    let second = import_vpk_to_library(&lib_dir, &src_dir_vpk).unwrap();
    assert_eq!(second.file_name, "skinpack_2_dir.vpk");
    assert_eq!(
        std::fs::read(lib_dir.join("library/skinpack_2_000.vpk")).unwrap(),
        ext_payload
    );

    // 3. Windows path tokens with `\$` inside double quotes must not be corrupted by compose/strip!
    let win_launcher = Path::new(r"C:\Users\$user\Glamour\glamour-launch.cmd");
    let composed = compose_launch_options("-novid", win_launcher, true);
    assert!(composed.contains(r"C:\Users\$user\Glamour\glamour-launch.cmd"));
    assert_eq!(strip_launch_options(&composed), "-novid");

    let _ = std::fs::remove_dir_all(&dir);
}
