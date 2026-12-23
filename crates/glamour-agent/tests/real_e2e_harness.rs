//! Cross-platform real-process End-to-End (E2E) test suite for Glamour.
//!
//! Spawns REAL compiled `glamour-agent` child processes (and real platform launchers)
//! mounted over REAL FUSE3 (`FOPEN_DIRECT_IO` on Linux) or REAL WinFsp v2.2 (on Windows),
//! talking to the REAL local Cloudflare Worker (`wrangler dev --local`: `workerd`, Durable
//! Object `MatchRoom`, local R2, local KV, and WebCrypto Ed25519 verification).
//!
//! Exercises `gameinfo.gi` search paths, `console.log` lifecycle, and held chunk handles
//! across matches. The simulator reads files directly and does not test memory-mapped pages.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use glamour_agent::config::{
    BridgeStateSnapshot, GlamourSettings, HeroModDescriptor, RosterPlayerReport, UiCommand,
};
use glamour_vrf::hash::resource_id_hash;
use glamour_vrf::kv3_ast::{Kv3Document, Kv3Node, Kv3Value};
use glamour_vrf::vpk::{
    VPK_INLINE_ARCHIVE, VpkArchive, VpkDirSpec, build_vpk_v2_dir, crc32,
};
use glamour_vrf::vrf::{
    RESOURCE_HEADER_VERSION, RerEntry, VrfBlock, VrfResource, serialize_rerl,
};

static DIR_SEQ: AtomicU64 = AtomicU64::new(1);

const SYNTHETIC_HEROES: &[&str] = &[
    "atlas",
    "nano",
    "drifter",
    "bookworm",
    "forge",
    "haze",
    "kelvin",
    "lash",
    "mirage",
    "shiv",
    "warden",
    "wraith",
];

const SAMPLE_GAMEINFO_GI: &str = r#""GameInfo"
{
	game 		"citadel"
	title 		"Citadel"
	FileSystem
	{
		SearchPaths
		{
			Game				citadel/addons
			Mod					citadel
			Write				citadel
			Game				citadel
			Game				core
		}
	}
}
"#;

fn unique_e2e_dir(tag: &str) -> PathBuf {
    let seq = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos();
    let dir = std::env::temp_dir().join(format!(
        "glamour_real_e2e_{tag}_{}_{}_{}",
        std::process::id(),
        seq,
        nanos
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp e2e dir");
    dir
}

fn pick_free_port() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind ephemeral port");
    listener.local_addr().unwrap().port()
}

fn live_vfs_supported() -> bool {
    #[cfg(target_os = "linux")]
    {
        Path::new("/dev/fuse").exists()
    }
    #[cfg(target_os = "windows")]
    {
        glamour_vfs::winfsp_fs::is_winfsp_installed()
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        false
    }
}

fn expected_live_mount_mode() -> &'static str {
    #[cfg(target_os = "linux")]
    {
        "fuse"
    }
    #[cfg(target_os = "windows")]
    {
        "winfsp"
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        "direct"
    }
}

// ---------------------------------------------------------------------------
// Synthetic Source 2 VRF + VPK fixture builders (zero Steam files needed)
// ---------------------------------------------------------------------------

fn serialize_kv3(root: Kv3Node) -> Vec<u8> {
    Kv3Document {
        format_guid: [0u8; 16],
        comp_method: 0,
        root,
    }
    .serialize(false)
    .expect("serialize KV3")
}

fn build_vpk_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut specs = Vec::with_capacity(entries.len());
    let mut inline_data = Vec::new();
    for (path, bytes) in entries {
        specs.push(VpkDirSpec {
            path: (*path).to_string(),
            crc32: crc32(bytes),
            archive_index: VPK_INLINE_ARCHIVE,
            entry_offset: inline_data.len() as u32,
            entry_length: bytes.len() as u32,
        });
        inline_data.extend_from_slice(bytes);
    }
    build_vpk_v2_dir(&specs, &inline_data).expect("build synthetic VPK")
}

fn make_soundstack_bytes() -> Vec<u8> {
    let root = Kv3Node::object(vec![(
        "citadel_8track_parameters".into(),
        Kv3Node::object(vec![(
            "operators".into(),
            Kv3Node::array(vec![
                Kv3Node::object(vec![
                    ("name".into(), Kv3Node::string("public")),
                    ("operator".into(), Kv3Node::string("util_null")),
                    (
                        "operator_variables".into(),
                        Kv3Node::object(vec![(
                            "vsnd_files_field_name_track_1".into(),
                            Kv3Node::object(vec![
                                ("data_type".into(), Kv3Node::string("string")),
                                ("value".into(), Kv3Node::string("vsnd_files")),
                            ]),
                        )]),
                    ),
                ]),
                Kv3Node::object(vec![
                    ("name".into(), Kv3Node::string("track1_parameters")),
                    ("operator".into(), Kv3Node::string("soundevent_param")),
                    ("vsnd_files_field_name".into(), Kv3Node::string("vsnd_files")),
                ]),
            ]),
        )]),
    )]);
    VrfResource {
        header_version: RESOURCE_HEADER_VERSION,
        resource_version: 1,
        blocks: vec![VrfBlock {
            tag: *b"DATA",
            data: serialize_kv3(root),
        }],
        trailing_data: Vec::new(),
    }
    .serialize()
    .expect("serialize soundstack")
}

fn make_heroes_vdata_bytes(slugs: &[&str]) -> Vec<u8> {
    let mut entries = Vec::with_capacity(slugs.len());
    for (idx, slug) in slugs.iter().enumerate() {
        let hero_id = (idx + 1) as i32;
        entries.push((
            format!("hero_{slug}"),
            Kv3Node::object(vec![
                (
                    "m_HeroID".into(),
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::Int32(hero_id),
                    },
                ),
                ("m_bDisabled".into(), Kv3Node::bool(false)),
                (
                    "m_eHeroDevelopmentState".into(),
                    Kv3Node::string("k_eHeroDevelopmentState_Released"),
                ),
                (
                    "m_strModelName".into(),
                    Kv3Node::string(format!("models/heroes_staging/{slug}/{slug}.vmdl")),
                ),
                (
                    "m_hGameSoundEventScript".into(),
                    Kv3Node::string(format!("soundevents/hero/{slug}.vsndevts")),
                ),
            ]),
        ));
    }
    VrfResource {
        header_version: RESOURCE_HEADER_VERSION,
        resource_version: 1,
        blocks: vec![VrfBlock {
            tag: *b"DATA",
            data: serialize_kv3(Kv3Node::object(entries)),
        }],
        trailing_data: Vec::new(),
    }
    .serialize()
    .expect("serialize heroes.vdata_c")
}

fn make_vtex_bytes(fill_byte: u8) -> Vec<u8> {
    // Valid VTex DATA header: version=1, flags=0, reflectivity=[1,1,1,1], width=4, height=4,
    // depth=1, format=RGBA8888 (4), num_mip_levels=1, picmip0_res=4, extra_data_offset=0, count=0.
    let mut data = Vec::with_capacity(40);
    data.extend_from_slice(&1u16.to_le_bytes()); // version
    data.extend_from_slice(&0u16.to_le_bytes()); // flags
    for _ in 0..4 {
        data.extend_from_slice(&1.0f32.to_le_bytes());
    }
    data.extend_from_slice(&4u16.to_le_bytes()); // width
    data.extend_from_slice(&4u16.to_le_bytes()); // height
    data.extend_from_slice(&1u16.to_le_bytes()); // depth
    data.push(4u8); // RGBA8888
    data.push(1u8); // num_mip_levels
    data.extend_from_slice(&4u32.to_le_bytes()); // picmip0_res
    data.extend_from_slice(&0u32.to_le_bytes()); // extra_data_offset
    data.extend_from_slice(&0u32.to_le_bytes()); // extra_data_count
    VrfResource {
        header_version: RESOURCE_HEADER_VERSION,
        resource_version: 1,
        blocks: vec![VrfBlock {
            tag: *b"DATA",
            data,
        }],
        trailing_data: vec![fill_byte; 4 * 4 * 4],
    }
    .serialize()
    .expect("serialize vtex")
}

fn make_material_bytes(slug: &str, variant: &str, tex_logical: &str) -> Vec<u8> {
    let rerl = serialize_rerl(&[RerEntry {
        resource_id: resource_id_hash(tex_logical),
        path: tex_logical.to_string(),
        flags: 0,
    }])
    .expect("serialize mat RERL");
    let data_root = Kv3Node::object(vec![
        ("m_shaderName".into(), Kv3Node::string("citadel_character.vfx")),
        ("glamour_hero".into(), Kv3Node::string(slug)),
        ("glamour_variant".into(), Kv3Node::string(variant)),
        (
            "m_intParams".into(),
            Kv3Node::array(vec![Kv3Node::object(vec![
                ("m_name".into(), Kv3Node::string("F_TRANSLUCENT")),
                (
                    "m_nValue".into(),
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::Int32(0),
                    },
                ),
            ])]),
        ),
        (
            "m_floatParams".into(),
            Kv3Node::array(vec![Kv3Node::object(vec![
                ("m_name".into(), Kv3Node::string("g_flOpacityScale1")),
                ("m_flValue".into(), Kv3Node::double(1.0)),
            ])]),
        ),
    ]);
    VrfResource {
        header_version: RESOURCE_HEADER_VERSION,
        resource_version: 1,
        blocks: vec![
            VrfBlock {
                tag: *b"RERL",
                data: rerl,
            },
            VrfBlock {
                tag: *b"DATA",
                data: serialize_kv3(data_root),
            },
        ],
        trailing_data: Vec::new(),
    }
    .serialize()
    .expect("serialize vmat")
}

fn make_model_bytes(slug: &str, variant: &str) -> Vec<u8> {
    let mat_logical = format!("models/heroes_staging/{slug}/materials/{slug}_body.vmat");
    let rerl = serialize_rerl(&[RerEntry {
        resource_id: resource_id_hash(&mat_logical),
        path: mat_logical.clone(),
        flags: 0,
    }])
    .expect("serialize model RERL");
    let mdat_root = Kv3Node::object(vec![(
        "m_sceneObjects".into(),
        Kv3Node::array(vec![Kv3Node::object(vec![
            (
                "m_vMinBounds".into(),
                Kv3Node::array(vec![
                    Kv3Node::double(-20.0),
                    Kv3Node::double(-20.0),
                    Kv3Node::double(0.0),
                ]),
            ),
            (
                "m_vMaxBounds".into(),
                Kv3Node::array(vec![
                    Kv3Node::double(20.0),
                    Kv3Node::double(20.0),
                    Kv3Node::double(72.0),
                ]),
            ),
            (
                "m_drawCalls".into(),
                Kv3Node::array(vec![Kv3Node::object(vec![
                    (
                        "m_nVertexCount".into(),
                        Kv3Node {
                            flag: 0,
                            value: Kv3Value::Int64(256),
                        },
                    ),
                    (
                        "m_nIndexCount".into(),
                        Kv3Node {
                            flag: 0,
                            value: Kv3Value::Int64(384),
                        },
                    ),
                    (
                        "m_nStartIndex".into(),
                        Kv3Node {
                            flag: 0,
                            value: Kv3Value::Int64(0),
                        },
                    ),
                    (
                        "m_nBaseVertex".into(),
                        Kv3Node {
                            flag: 0,
                            value: Kv3Value::Int64(0),
                        },
                    ),
                    ("m_material".into(), Kv3Node::string(mat_logical)),
                ])]),
            ),
        ])]),
    )]);
    let data_root = Kv3Node::object(vec![
        ("m_name".into(), Kv3Node::string(slug)),
        ("glamour_variant".into(), Kv3Node::string(variant)),
    ]);
    VrfResource {
        header_version: RESOURCE_HEADER_VERSION,
        resource_version: 1,
        blocks: vec![
            VrfBlock {
                tag: *b"RERL",
                data: rerl,
            },
            VrfBlock {
                tag: *b"DATA",
                data: serialize_kv3(data_root),
            },
            VrfBlock {
                tag: *b"MDAT",
                data: serialize_kv3(mdat_root),
            },
        ],
        trailing_data: Vec::new(),
    }
    .serialize()
    .expect("serialize vmdl")
}

fn make_soundevent_bytes(slug: &str) -> Vec<u8> {
    let root = Kv3Node::object(vec![(
        format!("Hero_{slug}.Cast"),
        Kv3Node::object(vec![
            ("type".into(), Kv3Node::string("citadel_default_3d")),
            (
                "vsnd_files".into(),
                Kv3Node::string(format!("sounds/abilities/{slug}/cast.vsnd")),
            ),
        ]),
    )]);
    VrfResource {
        header_version: RESOURCE_HEADER_VERSION,
        resource_version: 1,
        blocks: vec![VrfBlock {
            tag: *b"DATA",
            data: serialize_kv3(root),
        }],
        trailing_data: Vec::new(),
    }
    .serialize()
    .expect("serialize vsndevts")
}

fn make_pcm16_vsnd_bytes(amplitude: i16) -> Vec<u8> {
    let sample_rate: u32 = 22050;
    let sample_count: u32 = 2205;
    let mut pcm = Vec::with_capacity((sample_count as usize) * 2);
    for i in 0..sample_count {
        let s = if i % 2 == 0 { amplitude } else { -amplitude };
        pcm.extend_from_slice(&s.to_le_bytes());
    }
    let ctrl_root = Kv3Node::object(vec![
        ("_class".into(), Kv3Node::string("CVoiceContainerDefault")),
        (
            "m_vSound".into(),
            Kv3Node::object(vec![
                ("m_nFormat".into(), Kv3Node::string("PCM16")),
                (
                    "m_nBits".into(),
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::UInt32(16),
                    },
                ),
                (
                    "m_nRate".into(),
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::UInt32(sample_rate),
                    },
                ),
                (
                    "m_nChannels".into(),
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::UInt32(1),
                    },
                ),
                (
                    "m_nLoopStart".into(),
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::Int32(-1),
                    },
                ),
                ("m_flDuration".into(), Kv3Node::double(0.10)),
                (
                    "m_nSampleCount".into(),
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::UInt32(sample_count),
                    },
                ),
                (
                    "m_nStreamingSize".into(),
                    Kv3Node {
                        flag: 0,
                        value: Kv3Value::UInt32(pcm.len() as u32),
                    },
                ),
            ]),
        ),
    ]);
    VrfResource {
        header_version: RESOURCE_HEADER_VERSION,
        resource_version: 1,
        blocks: vec![VrfBlock {
            tag: *b"CTRL",
            data: serialize_kv3(ctrl_root),
        }],
        trailing_data: pcm,
    }
    .serialize()
    .expect("serialize vsnd")
}

fn build_synthetic_citadel_dir(root: &Path, heroes: &[&str]) -> PathBuf {
    let citadel = root.join("citadel");
    std::fs::create_dir_all(citadel.join("addons")).unwrap();
    std::fs::write(citadel.join("gameinfo.gi"), SAMPLE_GAMEINFO_GI).unwrap();
    std::fs::write(citadel.join("console.log"), "12/10 19:00:00 [Engine] Boot\n").unwrap();

    let mut owned: Vec<(String, Vec<u8>)> = vec![
        ("scripts/heroes.vdata_c".into(), make_heroes_vdata_bytes(heroes)),
        (
            "soundstacks/soundstack_citadel_8track_parameters.vsndstck_c".into(),
            make_soundstack_bytes(),
        ),
    ];
    for &slug in heroes {
        let tex_logical = format!("models/heroes_staging/{slug}/materials/{slug}_color.vtex");
        owned.push((
            format!("models/heroes_staging/{slug}/{slug}.vmdl_c"),
            make_model_bytes(slug, "vanilla"),
        ));
        owned.push((
            format!("models/heroes_staging/{slug}/materials/{slug}_body.vmat_c"),
            make_material_bytes(slug, "vanilla", &tex_logical),
        ));
        owned.push((format!("{tex_logical}_c"), make_vtex_bytes(0x10)));
        owned.push((
            format!("soundevents/hero/{slug}.vsndevts_c"),
            make_soundevent_bytes(slug),
        ));
        owned.push((
            format!("sounds/abilities/{slug}/cast.vsnd_c"),
            make_pcm16_vsnd_bytes(1100),
        ));
    }
    let refs: Vec<(&str, &[u8])> = owned.iter().map(|(k, v)| (k.as_str(), v.as_slice())).collect();
    std::fs::write(citadel.join("pak01_dir.vpk"), build_vpk_bytes(&refs)).unwrap();
    citadel
}

fn build_hero_mod_vpk(slug: &str, variant: &str, tex_fill: u8, audio_amp: Option<i16>) -> Vec<u8> {
    let tex_logical = format!("models/heroes_staging/{slug}/materials/{slug}_color.vtex");
    let mut owned = vec![
        (
            format!("models/heroes_staging/{slug}/{slug}.vmdl_c"),
            make_model_bytes(slug, variant),
        ),
        (
            format!("models/heroes_staging/{slug}/materials/{slug}_body.vmat_c"),
            make_material_bytes(slug, variant, &tex_logical),
        ),
        (format!("{tex_logical}_c"), make_vtex_bytes(tex_fill)),
    ];
    if let Some(amp) = audio_amp {
        owned.push((
            format!("sounds/abilities/{slug}/cast.vsnd_c"),
            make_pcm16_vsnd_bytes(amp),
        ));
    }
    let refs: Vec<(&str, &[u8])> = owned.iter().map(|(k, v)| (k.as_str(), v.as_slice())).collect();
    build_vpk_bytes(&refs)
}

// ---------------------------------------------------------------------------
// Real local Cloudflare Worker (`wrangler dev --local`) or fallback harness
// ---------------------------------------------------------------------------

struct WranglerServer {
    child: Child,
    base_url: String,
    _persist_dir: PathBuf,
}

impl Drop for WranglerServer {
    fn drop(&mut self) {
        let pid = self.child.id();
        #[cfg(unix)]
        {
            let _ = Command::new("kill")
                .args(["-TERM", &format!("-{pid}")])
                .status();
            std::thread::sleep(Duration::from_millis(150));
            let _ = Command::new("kill")
                .args(["-KILL", &format!("-{pid}")])
                .status();
        }
        #[cfg(windows)]
        {
            let _ = Command::new("taskkill")
                .args(["/F", "/T", "/PID", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn try_start_real_wrangler(base_dir: &Path) -> Option<WranglerServer> {
    try_start_real_wrangler_at(base_dir.join("wrangler_state")).await
}

async fn try_start_real_wrangler_at(persist_dir: PathBuf) -> Option<WranglerServer> {
    let server_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../server");
    #[cfg(windows)]
    let wrangler_bin = server_dir.join("node_modules/.bin/wrangler.cmd");
    #[cfg(not(windows))]
    let wrangler_bin = server_dir.join("node_modules/.bin/wrangler");

    let require_wrangler = std::env::var("GLAMOUR_E2E_REQUIRE_WRANGLER")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

    if !wrangler_bin.exists() {
        assert!(
            !require_wrangler,
            "GLAMOUR_E2E_REQUIRE_WRANGLER=1 set, but {} is missing (run `cd server && npm ci`)",
            wrangler_bin.display()
        );
        return None;
    }

    std::fs::create_dir_all(&persist_dir).unwrap();
    let http_listener = TcpListener::bind(("127.0.0.1", 0)).expect("reserve Wrangler port");
    let port = http_listener.local_addr().unwrap().port();
    let insp_port = pick_free_port();
    drop(http_listener);
    let base_url = format!("http://127.0.0.1:{port}");

    let mut cmd = Command::new(&wrangler_bin);
    cmd.current_dir(&server_dir)
        .args([
            "dev",
            "--local",
            "--ip",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--inspector-port",
            &insp_port.to_string(),
            "--persist-to",
            &persist_dir.to_string_lossy(),
            "--show-interactive-dev-session=false",
            "--log-level",
            "warn",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let child = cmd.spawn().expect("spawn wrangler dev");
    let mut srv = WranglerServer {
        child,
        base_url: base_url.clone(),
        _persist_dir: persist_dir,
    };

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(25), async {
        loop {
            if let Some(status) = srv.child.try_wait().expect("poll wrangler dev") {
                panic!("wrangler dev exited with {status} before {base_url}/health was ready");
            }
            if let Ok(resp) = http.get(format!("{base_url}/health")).send().await
                && resp.status().is_success()
                && let Ok(val) = resp.json::<serde_json::Value>().await
                && val["ok"] == true
                && val["service"] == "glamour-server"
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("wrangler dev did not become healthy at {base_url}/health within 25s"));
    Some(srv)
}

// ---------------------------------------------------------------------------
// Real `glamour-agent` child process + Source2EngineSimulator
// ---------------------------------------------------------------------------

struct RealAgentHandle {
    child: Child,
    citadel_dir: PathBuf,
    bridge_url: String,
    token: String,
    log_path: PathBuf,
    http: reqwest::Client,
}

impl RealAgentHandle {
    async fn spawn(
        player_root: &Path,
        citadel_dir: PathBuf,
        server_url: &str,
        settings: GlamourSettings,
    ) -> Self {
        let cfg_dir = player_root.join("config");
        let state_dir = player_root.join("state");
        let cache_dir = player_root.join("cache");
        let local_app_data = player_root.join("localappdata");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();
        std::fs::create_dir_all(&local_app_data).unwrap();

        let mut cfg = settings;
        cfg.server_url = server_url.to_string();
        cfg.save(&cfg_dir.join("settings.json")).unwrap();

        let ready_file = player_root.join("ready.json");
        let _ = std::fs::remove_file(&ready_file);
        let log_path = player_root.join("glamour-agent.log");
        let log_file = File::create(&log_path).expect("create agent log");
        let out_file = File::create(player_root.join("glamour-agent-out.log")).unwrap();

        let bin = PathBuf::from(env!("CARGO_BIN_EXE_glamour-agent"));
        let mut cmd = Command::new(&bin);
        cmd.args([
            "--citadel-dir",
            &citadel_dir.to_string_lossy(),
            "--config-dir",
            &cfg_dir.to_string_lossy(),
            "--server-url",
            server_url,
            "--bridge-port",
            "0",
            "--ready-file",
            &ready_file.to_string_lossy(),
        ])
        .env("XDG_STATE_HOME", &state_dir)
        .env("XDG_CACHE_HOME", &cache_dir)
        .env("LOCALAPPDATA", &local_app_data)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out_file))
        .stderr(Stdio::from(log_file));

        let mut child = cmd.spawn().expect("spawn real glamour-agent binary");

        let deadline = Instant::now() + Duration::from_secs(30);
        let mut ready_json: Option<serde_json::Value> = None;
        while Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                let logs = std::fs::read_to_string(&log_path).unwrap_or_default();
                panic!("glamour-agent exited early ({status}) before writing ready file!\nLogs:\n{logs}");
            }
            if let Ok(raw) = std::fs::read_to_string(&ready_file)
                && !raw.trim().is_empty()
                && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
            {
                ready_json = Some(val);
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let val = ready_json.unwrap_or_else(|| {
            let logs = std::fs::read_to_string(&log_path).unwrap_or_default();
            panic!("glamour-agent did not become ready within 30s!\nLogs:\n{logs}");
        });

        let port = val["port"].as_u64().expect("ready port") as u16;
        let token = val["token"].as_str().expect("ready token").to_string();
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();

        Self {
            child,
            citadel_dir,
            bridge_url: format!("http://127.0.0.1:{port}"),
            token,
            log_path,
            http,
        }
    }

    async fn state(&self) -> BridgeStateSnapshot {
        let resp = self
            .http
            .get(format!("{}/api/state?token={}", self.bridge_url, self.token))
            .send()
            .await
            .expect("GET /api/state");
        assert!(resp.status().is_success(), "GET /api/state failed: {}", resp.status());
        resp.json::<BridgeStateSnapshot>()
            .await
            .expect("parse BridgeStateSnapshot")
    }

    async fn published(&self) -> BTreeMap<String, HeroModDescriptor> {
        let resp = self
            .http
            .get(format!(
                "{}/api/published?token={}",
                self.bridge_url, self.token
            ))
            .send()
            .await
            .expect("GET /api/published");
        assert!(
            resp.status().is_success(),
            "GET /api/published failed: {}",
            resp.status()
        );
        let body: serde_json::Value = resp.json().await.expect("parse /api/published JSON");
        let slices: Vec<HeroModDescriptor> =
            serde_json::from_value(body["slices"].clone()).expect("parse published slices");
        slices
            .into_iter()
            .map(|d| (d.hero_slug.clone(), d))
            .collect()
    }

    async fn send_cmd(&self, cmd: &UiCommand) {
        let resp = self
            .http
            .post(format!("{}/api/cmd?token={}", self.bridge_url, self.token))
            .json(cmd)
            .send()
            .await
            .expect("POST /api/cmd");
        assert!(resp.status().is_success(), "POST /api/cmd failed: {}", resp.status());
    }

    fn append_console_line(&self, line: &str) {
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.citadel_dir.join("console.log"))
            .expect("open console.log");
        writeln!(f, "{line}").expect("write console.log");
        f.flush().expect("flush console.log");
    }

    async fn wait_for_upload_idle(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        // Brief pause so background `sync_local_loadout_to_registry` starts if mods exist.
        tokio::time::sleep(Duration::from_millis(250)).await;
        while Instant::now() < deadline {
            let st = self.state().await;
            let active = st.sync_progress.as_ref().is_some_and(|p| p.active);
            if !active {
                let logs = self.read_logs();
                if logs.contains("[glamour-sync] loadout sync complete")
                    || logs.contains("shareable_heroes=0")
                {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!(
            "timed out waiting for local loadout sync to finish!\nLogs:\n{}",
            self.read_logs()
        );
    }

    fn read_logs(&self) -> String {
        std::fs::read_to_string(&self.log_path).unwrap_or_default()
    }

    async fn shutdown_clean(mut self) -> String {
        let _ = self
            .http
            .post(format!(
                "{}/api/shutdown?clean=true&token={}",
                self.bridge_url, self.token
            ))
            .send()
            .await;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.read_logs()
    }
}

impl Drop for RealAgentHandle {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            #[cfg(unix)]
            {
                let pid = self.child.id();
                let _ = Command::new("kill")
                    .args(["-TERM", &pid.to_string()])
                    .status();
                for _ in 0..40 {
                    if self.child.try_wait().ok().flatten().is_some() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            if self.child.try_wait().ok().flatten().is_none() {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
        #[cfg(target_os = "linux")]
        {
            let mp = self.citadel_dir.join("glamour");
            let _ = Command::new("fusermount3")
                .args(["-uz"])
                .arg(&mp)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

/// Simulates Deadlock's `filesystem_stdio.dll` (`CPackedStore`) mounted on `<citadel_dir>/glamour/`.
///
/// Opens and HOLDS OPEN OS file handles to `pak01_XXX.vpk` with `FILE_SHARE_READ` across
/// Hideout -> Match 1 -> Disconnect & Rejoin -> Match 2.
struct Source2EngineSimulator {
    mount_dir: PathBuf,
    dir_vpk: VpkArchive,
    held_chunks: BTreeMap<u16, File>,
}

impl Source2EngineSimulator {
    fn attach(citadel_dir: &Path) -> Self {
        // 1. Verify gameinfo.gi places `Game citadel/glamour` strictly above `citadel/addons` and `citadel`.
        let gi = std::fs::read_to_string(citadel_dir.join("gameinfo.gi"))
            .expect("read patched gameinfo.gi");
        let idx_glamour = gi
            .find("citadel/glamour")
            .expect("gameinfo.gi must include citadel/glamour");
        let idx_addons = gi
            .find("citadel/addons")
            .expect("gameinfo.gi must include citadel/addons");
        assert!(
            idx_glamour < idx_addons,
            "citadel/glamour must have higher priority than citadel/addons in gameinfo.gi"
        );

        let mount_dir = citadel_dir.join("glamour");
        let dir_vpk = VpkArchive::open(mount_dir.join("pak01_dir.vpk"))
            .expect("Source2 must parse mounted glamour/pak01_dir.vpk");

        Self {
            mount_dir,
            dir_vpk,
            held_chunks: BTreeMap::new(),
        }
    }

    fn open_chunk_held(&mut self, archive_index: u16) -> &mut File {
        self.held_chunks.entry(archive_index).or_insert_with(|| {
            let chunk_path = self.mount_dir.join(format!("pak01_{archive_index:03}.vpk"));
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                OpenOptions::new()
                    .read(true)
                    .share_mode(1) // FILE_SHARE_READ (exact deadlock.exe flag)
                    .open(&chunk_path)
                    .unwrap_or_else(|e| panic!("open WinFsp chunk {}: {e}", chunk_path.display()))
            }
            #[cfg(not(windows))]
            {
                OpenOptions::new()
                    .read(true)
                    .open(&chunk_path)
                    .unwrap_or_else(|e| panic!("open FUSE3 chunk {}: {e}", chunk_path.display()))
            }
        })
    }

    /// Read a resource from its VPK entry offset on a held chunk handle.
    fn read_vrf_on_held_handle(&mut self, vpk_path: &str) -> VrfResource {
        let entry = self
            .dir_vpk
            .get(vpk_path)
            .unwrap_or_else(|| panic!("missing virtual VPK entry '{vpk_path}'"))
            .clone();
        assert_ne!(
            entry.archive_index, VPK_INLINE_ARCHIVE,
            "expected hero chunk slot for '{vpk_path}'"
        );
        assert!(entry.preload.is_empty(), "unexpected VPK preload for {vpk_path}");
        let f = self.open_chunk_held(entry.archive_index);
        f.seek(SeekFrom::Start(entry.entry_offset as u64)).expect("seek chunk");
        let mut hdr = [0u8; 16];
        f.read_exact(&mut hdr).expect("read VRF header");
        let file_size = u32::from_le_bytes(hdr[0..4].try_into().unwrap()) as usize;
        let header_ver = u16::from_le_bytes(hdr[4..6].try_into().unwrap());
        assert_eq!(header_ver, RESOURCE_HEADER_VERSION, "bad VRF header on {vpk_path}");
        assert!(file_size >= 16 && file_size <= entry.entry_length as usize);

        // Read enough to cover header + blocks + reasonable streaming tail (synthetic assets < 256 KiB).
        let read_total = (file_size + 65536).min(entry.entry_length as usize);
        let mut full = vec![0u8; read_total];
        f.seek(SeekFrom::Start(entry.entry_offset as u64)).unwrap();
        f.read_exact(&mut full).expect("read VRF body");
        VrfResource::parse(&full)
            .unwrap_or_else(|e| panic!("VrfResource::parse failed for '{vpk_path}': {e}"))
    }

    /// Reads a hero's `.vmdl_c`, resolves its `RERL` material, and reads the material + texture
    /// chain on held chunk handles, returning `(model_rerl_mat_path, mat_variant_str, tex_fill_byte)`.
    fn inspect_hero_visual_chain(&mut self, slug: &str) -> (String, String, Option<u8>) {
        let model_path = format!("models/heroes_staging/{slug}/{slug}.vmdl_c");
        let mdl = self.read_vrf_on_held_handle(&model_path);
        let mat_logical = mdl.rerl_entries().unwrap()[0].path.clone();
        if !mat_logical.starts_with("models/glamour/") {
            // Vanilla material lives in stock pak01_dir.vpk, not glamour chunk.
            let mdl_strings = mdl.kv3_strings_in(b"DATA").unwrap_or_default();
            let variant = mdl_strings
                .into_iter()
                .find(|s| s != slug)
                .unwrap_or_else(|| "vanilla".into());
            return (mat_logical, variant, None);
        }
        let mat_c = format!("{mat_logical}_c");
        let mat = self.read_vrf_on_held_handle(&mat_c);
        let mat_strings = mat.kv3_strings_in(b"DATA").unwrap_or_default();
        let variant = mat_strings
            .iter()
            .find(|s| s.starts_with("mod_"))
            .cloned()
            .unwrap_or_else(|| "unknown".into());
        let tex_fill = mat.rerl_entries().ok().and_then(|refs| {
            let tex_logical = refs.first()?.path.as_str();
            if tex_logical.starts_with("models/glamour/") {
                let tex = self.read_vrf_on_held_handle(&format!("{tex_logical}_c"));
                tex.trailing_data.first().copied()
            } else {
                None
            }
        });
        (mat_logical, variant, tex_fill)
    }

    /// Reads `soundevents/hero/{slug}.vsndevts_c` from the mounted VPK, resolves the rotating
    /// `vsnd_files_r{sound_gen}` slot path for `Hero_{slug}.Cast`, reads the `.vsnd_c` VRF on the
    /// held OS chunk handle, and returns the first PCM16 LE `i16` sample amplitude.
    fn inspect_hero_audio_sample(&mut self, slug: &str, sound_gen: u8) -> i16 {
        let se_path = format!("soundevents/hero/{slug}.vsndevts_c");
        let se_entry = self
            .dir_vpk
            .get(&se_path)
            .unwrap_or_else(|| panic!("missing virtual soundevent entry '{se_path}'"))
            .clone();
        let se_vrf = if se_entry.archive_index == VPK_INLINE_ARCHIVE {
            let raw = self
                .dir_vpk
                .read_entry(&se_path)
                .unwrap_or_else(|e| panic!("read inline soundevent '{se_path}': {e}"));
            VrfResource::parse(&raw)
                .unwrap_or_else(|e| panic!("parse inline soundevent '{se_path}': {e}"))
        } else {
            self.read_vrf_on_held_handle(&se_path)
        };
        let data_blk = se_vrf
            .blocks
            .iter()
            .find(|b| &b.tag == b"DATA")
            .unwrap_or_else(|| panic!("soundevent '{se_path}' missing DATA block"));
        let doc = Kv3Document::parse(&data_blk.data)
            .unwrap_or_else(|e| panic!("parse soundevent KV3 '{se_path}': {e}"));
        let ev_key = format!("Hero_{slug}.Cast");
        let field_key = format!("vsnd_files_r{sound_gen}");
        let vsnd_logical = doc
            .root
            .get(&ev_key)
            .and_then(|ev| ev.get(&field_key))
            .and_then(|n| match &n.value {
                Kv3Value::String(s) => Some(s.clone()),
                Kv3Value::Array(items) => items.first().and_then(Kv3Node::as_str).map(str::to_string),
                _ => None,
            })
            .unwrap_or_else(|| {
                panic!("soundevent '{se_path}' missing '{ev_key}.{field_key}'")
            });
        let vsnd_c = format!("{vsnd_logical}_c");
        let vsnd_vrf = self.read_vrf_on_held_handle(&vsnd_c);
        assert!(
            vsnd_vrf.trailing_data.len() >= 2,
            "expected PCM16 trailing data in '{vsnd_c}', got {} bytes",
            vsnd_vrf.trailing_data.len()
        );
        i16::from_le_bytes([vsnd_vrf.trailing_data[0], vsnd_vrf.trailing_data[1]])
    }

    fn close_all_handles(&mut self) {
        self.held_chunks.clear();
    }
}

// ---------------------------------------------------------------------------
// Scenario 1: Bidirectional Pre-Load Sync + Match Handshake Race (2 real agents + real workerd)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_real_agents_bidirectional_preload_and_handshake_race() {
    if !live_vfs_supported() {
        eprintln!("[real_e2e] skipping: live VFS (FUSE3/WinFsp) unavailable on this host");
        return;
    }

    let base = unique_e2e_dir("bidir_race");
    let Some(srv) = try_start_real_wrangler(&base).await else {
        eprintln!("[real_e2e] skipping: server/node_modules/.bin/wrangler unavailable");
        let _ = std::fs::remove_dir_all(&base);
        return;
    };

    // A has one combined mod. B equips a skin and audio from separate R2 uploads.
    let dir_a = base.join("player_a");
    let dir_b = base.join("player_b");
    let cit_a = build_synthetic_citadel_dir(&dir_a, SYNTHETIC_HEROES);
    let cit_b = build_synthetic_citadel_dir(&dir_b, SYNTHETIC_HEROES);

    std::fs::write(
        cit_a.join("addons/pak01_dir.vpk"),
        build_hero_mod_vpk("nano", "mod_player_a_calico", 0xAA, Some(3200)),
    )
    .unwrap();
    std::fs::write(
        cit_b.join("addons/pak01_dir.vpk"),
        build_hero_mod_vpk("atlas", "mod_player_b_abrams", 0xBB, None),
    )
    .unwrap();

    std::fs::write(
        cit_b.join("addons/pak02_dir.vpk"),
        build_vpk_bytes(&[("sounds/abilities/atlas/cast.vsnd_c", &make_pcm16_vsnd_bytes(2700))]),
    )
    .unwrap();
    std::fs::write(
        cit_a.join("addons/pak03_dir.vpk"),
        build_hero_mod_vpk("forge", "mod_engineer", 0xCC, None),
    ).unwrap();
    std::fs::write(
        cit_b.join("addons/pak03_dir.vpk"),
        build_hero_mod_vpk("forge", "mod_other", 0xDD, None),
    ).unwrap();

    let trusted_settings = GlamourSettings {
        allow_stranger_uploads: true,
        allow_stranger_custom_skins: true,
        allow_stranger_custom_audio: true,
        max_download_wait_ms: 4000,
        ..Default::default()
    };

    let agent_a = RealAgentHandle::spawn(&dir_a, cit_a.clone(), &srv.base_url, trusted_settings.clone()).await;
    let agent_b = RealAgentHandle::spawn(&dir_b, cit_b.clone(), &srv.base_url, trusted_settings).await;

    let st_a = agent_a.state().await;
    let st_b = agent_b.state().await;
    assert_eq!(st_a.mount_mode.as_deref(), Some(expected_live_mount_mode()));
    assert_eq!(st_b.mount_mode.as_deref(), Some(expected_live_mount_mode()));

    // Wait for BOTH real agents to upload their slices to real Cloudflare Worker R2 + KV!
    agent_a.wait_for_upload_idle(Duration::from_secs(20)).await;
    agent_b.wait_for_upload_idle(Duration::from_secs(20)).await;

    let published = agent_b.published().await;
    let atlas = &published["atlas"];
    assert_eq!(atlas.source, "r2");
    assert!(atlas.has_visuals && atlas.has_audio);
    assert_ne!(atlas.slice_sha256, atlas.audio_layer.as_ref().unwrap().slice_sha256);

    // Attach Source2 simulators and hold open chunk handles in Hideout before Match 1!
    let mut s2_a = Source2EngineSimulator::attach(&cit_a);
    let mut s2_b = Source2EngineSimulator::attach(&cit_b);

    // Pre-match Hideout check: Player A sees own nano mod & vanilla atlas; Player B sees own atlas mod & vanilla nano.
    let (a_pre_atlas_mat, _, _) = s2_a.inspect_hero_visual_chain("atlas");
    assert!(!a_pre_atlas_mat.starts_with("models/glamour/"));
    let (b_pre_nano_mat, _, _) = s2_b.inspect_hero_visual_chain("nano");
    assert!(!b_pre_nano_mat.starts_with("models/glamour/"));

    // RACE TEST: Player A receives `Lobby created` FIRST and starts loading `Map: "start"` (reading
    // `atlas.vmdl_c` on a background thread) 350ms BEFORE Player B even writes `Lobby created`!
    agent_a.append_console_line("12/10 19:10:00 Lobby 555000111 for Match 990001 created");
    tokio::time::sleep(Duration::from_millis(120)).await;
    agent_a.append_console_line("12/10 19:10:00 [Client] Map: \"start\"");

    // Start Player A's blocking Deadlock resource load of `atlas` BEFORE Player B joins!
    let a_load_task = tokio::task::spawn_blocking(move || {
        let res = s2_a.inspect_hero_visual_chain("atlas");
        (s2_a, res)
    });

    // Simulate real-world cross-machine log/network skew: Player B joins 350ms AFTER Player A's map load began!
    tokio::time::sleep(Duration::from_millis(350)).await;
    agent_b.append_console_line("12/10 19:10:01 Lobby 555000111 for Match 990001 created");
    tokio::time::sleep(Duration::from_millis(120)).await;
    agent_b.append_console_line("12/10 19:10:01 [Client] Map: \"start\"");

    // Player B also loads `nano` right as `Map: "start"` fires!
    let b_load_task = tokio::task::spawn_blocking(move || {
        let res = s2_b.inspect_hero_visual_chain("nano");
        (s2_b, res)
    });

    let (mut s2_a, (a_atlas_mat, a_atlas_var, a_atlas_tex)) = a_load_task.await.unwrap();
    let (mut s2_b, (b_nano_mat, b_nano_var, b_nano_tex)) = b_load_task.await.unwrap();

    // BOTH PLAYERS MUST SEE EACH OTHER'S EXACT REMAPPED SKINS + TEXTURES ON THE VERY FIRST LOAD!
    assert!(
        a_atlas_mat.starts_with("models/glamour/atlas/r"),
        "Player A must see Player B's atlas skin on FIRST map load despite 350ms join skew! got mat={a_atlas_mat}\nLogs A:\n{}\nLogs B:\n{}",
        agent_a.read_logs(),
        agent_b.read_logs()
    );
    assert_eq!(a_atlas_var, "mod_player_b_abrams");
    assert_eq!(a_atlas_tex, Some(0xBB));

    assert!(
        b_nano_mat.starts_with("models/glamour/nano/r"),
        "Player B must see Player A's nano skin on FIRST map load! got mat={b_nano_mat}\nLogs B:\n{}",
        agent_b.read_logs()
    );
    assert_eq!(b_nano_var, "mod_player_a_calico");
    assert_eq!(b_nano_tex, Some(0xAA));

    // Verify both agents report green `Loaded` with `missedWindow == false`!
    let snap_a = agent_a.state().await;
    let peer_b_on_a = snap_a
        .match_state
        .peers
        .iter()
        .find(|p| p.hero_slug == "atlas")
        .expect("Player B atlas record on A");
    assert_eq!(peer_b_on_a.status, "Loaded");
    assert!(!peer_b_on_a.missed_window);

    let snap_b = agent_b.state().await;
    let peer_a_on_b = snap_b
        .match_state
        .peers
        .iter()
        .find(|p| p.hero_slug == "nano")
        .expect("Player A nano record on B");
    assert_eq!(peer_a_on_b.status, "Loaded");
    assert!(!peer_a_on_b.missed_window);

    // Finishing the separate audio download must not replace the model or its dependencies.
    for _ in 0..100 {
        let state = agent_a.state().await;
        if state.match_state.peers.iter().any(|p| {
            p.hero_slug == "atlas" && p.audio_status.as_deref() == Some("Loaded")
        }) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(s2_a.inspect_hero_audio_sample("atlas", agent_a.state().await.sound_gen), 2700);
    assert_eq!(s2_a.inspect_hero_visual_chain("atlas").1, "mod_player_b_abrams");

    // The roster can change between reading the model and following its material references.
    let deadline = Instant::now() + Duration::from_secs(8);
    while !agent_a.state().await.match_state.peers.iter().any(|p| p.hero_slug == "forge" && p.status == "Prefer Local") {
        assert!(Instant::now() < deadline, "{}", agent_a.read_logs());
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let model = s2_a.read_vrf_on_held_handle("models/heroes_staging/forge/forge.vmdl_c");
    let material = model.rerl_entries().unwrap()[0].path.clone();
    agent_a.send_cmd(&UiCommand::ReportRoster {
        local_hero_slug: Some("nano".into()),
        players: vec![],
    }).await;
    let deadline = Instant::now() + Duration::from_secs(8);
    while !agent_a.state().await.match_state.peers.iter().any(|p| p.hero_slug == "forge" && p.missed_window) {
        assert!(Instant::now() < deadline, "{}", agent_a.read_logs());
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let mat = s2_a.read_vrf_on_held_handle(&format!("{material}_c"));
    let texture = mat.rerl_entries().unwrap()[0].path.clone();
    let tex = s2_a.read_vrf_on_held_handle(&format!("{texture}_c"));
    assert_eq!(tex.trailing_data.first(), Some(&0xCC));
    assert_eq!(s2_a.inspect_hero_audio_sample("atlas", agent_a.state().await.sound_gen), 2700);

    // Hiding a peer must finish outstanding dependencies but revoke the next model read.
    let atlas_root = s2_a.read_vrf_on_held_handle("models/heroes_staging/atlas/atlas.vmdl_c");
    let atlas_material = atlas_root.rerl_entries().unwrap()[0].path.clone();
    agent_a.send_cmd(&UiCommand::SetPeerOverride {
        peer_id: st_b.device_id,
        hidden: Some(true),
        muted: None,
        trusted: None,
    }).await;
    assert_eq!(atlas_material, a_atlas_mat);
    let held = s2_a.read_vrf_on_held_handle(&format!("{atlas_material}_c"));
    let atlas_texture = held.rerl_entries().unwrap()[0].path.clone();
    assert_eq!(atlas_texture.rsplit_once('/').unwrap().0, atlas_material.rsplit_once('/').unwrap().0);
    let tex = s2_a.read_vrf_on_held_handle(&format!("{atlas_texture}_c"));
    assert_eq!(tex.trailing_data.first(), Some(&0xBB));
    assert!(!s2_a.inspect_hero_visual_chain("atlas").0.starts_with("models/glamour/"));

    // Clean teardown: close held handles, shut down both agents cleanly, verify gameinfo.gi restored!
    s2_a.close_all_handles();
    s2_b.close_all_handles();
    let _ = agent_a.shutdown_clean().await;
    let _ = agent_b.shutdown_clean().await;
    assert!(
        !std::fs::read_to_string(cit_a.join("gameinfo.gi"))
            .unwrap()
            .contains("citadel/glamour"),
        "Player A gameinfo.gi must be cleanly restored on exit"
    );
    assert!(
        !std::fs::read_to_string(cit_b.join("gameinfo.gi"))
            .unwrap()
            .contains("citadel/glamour"),
        "Player B gameinfo.gi must be cleanly restored on exit"
    );
    drop(srv);
    let _ = std::fs::remove_dir_all(&base);
}

// ---------------------------------------------------------------------------
// Scenario 2: Large loadouts, off-pick audio, and match isolation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_real_agents_many_mods_survive_confirmation_and_clear_on_match_end() {
    if !live_vfs_supported() {
        eprintln!("[real_e2e] skipping: live VFS (FUSE3/WinFsp) unavailable on this host");
        return;
    }

    let base = unique_e2e_dir("many_mods_late");
    let Some(srv) = try_start_real_wrangler(&base).await else {
        eprintln!("[real_e2e] skipping: server/node_modules/.bin/wrangler unavailable");
        let _ = std::fs::remove_dir_all(&base);
        return;
    };

    let dir_a = base.join("player_a");
    let dir_b = base.join("player_b");
    let cit_a = build_synthetic_citadel_dir(&dir_a, SYNTHETIC_HEROES);
    let cit_b = build_synthetic_citadel_dir(&dir_b, SYNTHETIC_HEROES);

    // Player A installs 10 hero mods including audio for a hero they will not play.
    for (idx, &slug) in SYNTHETIC_HEROES.iter().take(10).enumerate() {
        let vpk_name = format!("pak{:02}_dir.vpk", idx + 1);
        std::fs::write(
            cit_a.join("addons").join(vpk_name),
            build_hero_mod_vpk(slug, &format!("mod_multi_{slug}"), (0x30 + idx) as u8, (slug == "nano").then_some(4400)),
        )
        .unwrap();
    }

    let trusted_settings = GlamourSettings {
        allow_stranger_uploads: true,
        allow_stranger_custom_skins: true,
        allow_stranger_custom_audio: true,
        max_download_wait_ms: 2500,
        ..Default::default()
    };
    let agent_a = RealAgentHandle::spawn(&dir_a, cit_a.clone(), &srv.base_url, trusted_settings.clone()).await;
    let agent_b = RealAgentHandle::spawn(&dir_b, cit_b.clone(), &srv.base_url, trusted_settings).await;

    agent_a.wait_for_upload_idle(Duration::from_secs(30)).await;
    agent_b.wait_for_upload_idle(Duration::from_secs(15)).await;

    let mut s2_b = Source2EngineSimulator::attach(&cit_b);
    let idle_sound_gen = agent_b.state().await.sound_gen;

    // Match 1 begins: both join room. Player A has 10 mods and has NOT confirmed hero yet.
    agent_a.append_console_line("12/10 19:15:00 Lobby 666000111 for Match 990002 created");
    agent_b.append_console_line("12/10 19:15:00 Lobby 666000111 for Match 990002 created");
    tokio::time::sleep(Duration::from_millis(600)).await;

    // A mod's sounds mount after its skin already reports Loaded. Only nano's mod has sounds, so
    // the sound slot changes when they are in place.
    for _ in 0..100 {
        let snap = agent_b.state().await;
        if snap.match_state.peers.iter().filter(|p| p.status == "Loaded").count() == 10
            && snap.sound_gen != idle_sound_gen
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let before = agent_b.state().await;
    assert_eq!(before.match_state.peers.iter().filter(|p| p.status == "Loaded").count(), 10,
        "all ten mods should load before confirmation\n{}", agent_b.read_logs());
    assert_ne!(before.sound_gen, idle_sound_gen, "nano's sounds should load before confirmation\n{}", agent_b.read_logs());
    assert_eq!(s2_b.inspect_hero_audio_sample("nano", before.sound_gen), 4400);

    // Now Player A's Panorama `#TopBar` reports local hero `drifter` (just like Match 1 at T+16s!).
    agent_a
        .send_cmd(&UiCommand::ReportRoster {
            local_hero_slug: Some("drifter".into()),
            players: vec![RosterPlayerReport {
                hero_slug: "drifter".into(),
                player_name: "rndaom".into(),
                is_local: true,
                team: "ally".into(),
            }],
        })
        .await;

    for _ in 0..80 {
        if agent_b.read_logs().contains("hero=drifter mods=10") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(agent_b.read_logs().contains("hero=drifter mods=10"));
    let after = agent_b.state().await;
    assert_eq!(after.match_state.peers.len(), 10);
    assert_eq!(s2_b.inspect_hero_audio_sample("nano", after.sound_gen), 4400);
    let (rejoin_mat, rejoin_var, rejoin_tex) = s2_b.inspect_hero_visual_chain("drifter");
    assert!(rejoin_mat.starts_with("models/glamour/drifter/r"));
    assert_eq!(rejoin_var, "mod_multi_drifter");
    assert_eq!(rejoin_tex, Some(0x32)); // drifter is index 2 in SYNTHETIC_HEROES

    // Match 1 ends -> Match 2 starts -> drifter MUST revert cleanly to vanilla on the SAME held handle!
    agent_b.append_console_line("12/10 19:30:00 Lobby 666000111 for Match 990002 destroyed");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (post_mat, _, _) = s2_b.inspect_hero_visual_chain("drifter");
    assert!(
        !post_mat.starts_with("models/glamour/"),
        "Match 1 peer drifter skin must cleanly revert to vanilla after Lobby destroyed!"
    );

    s2_b.close_all_handles();
    let _ = agent_a.shutdown_clean().await;
    let _ = agent_b.shutdown_clean().await;
    drop(srv);
    let _ = std::fs::remove_dir_all(&base);
}

// ---------------------------------------------------------------------------
// Scenario 3: Mid-Match Default Public Safe Mode -> Click Allow -> Honest LATE -> Rejoin
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_real_agents_mid_match_allow_honest_late_and_rejoin() {
    if !live_vfs_supported() {
        eprintln!("[real_e2e] skipping: live VFS (FUSE3/WinFsp) unavailable on this host");
        return;
    }

    let base = unique_e2e_dir("mid_match_allow");
    let Some(srv) = try_start_real_wrangler(&base).await else {
        eprintln!("[real_e2e] skipping: server/node_modules/.bin/wrangler unavailable");
        let _ = std::fs::remove_dir_all(&base);
        return;
    };

    let dir_a = base.join("player_a");
    let dir_b = base.join("player_b");
    let cit_a = build_synthetic_citadel_dir(&dir_a, SYNTHETIC_HEROES);
    let cit_b = build_synthetic_citadel_dir(&dir_b, SYNTHETIC_HEROES);

    std::fs::write(
        cit_a.join("addons/pak01_dir.vpk"),
        build_hero_mod_vpk("bookworm", "mod_pudgy_paige", 0xDD, None),
    )
    .unwrap();

    // Default safe mode (`allow_stranger_uploads = false`)!
    let safe_settings = GlamourSettings {
        allow_stranger_uploads: false,
        max_download_wait_ms: 3000,
        ..Default::default()
    };
    let agent_a = RealAgentHandle::spawn(&dir_a, cit_a.clone(), &srv.base_url, safe_settings.clone()).await;
    let agent_b = RealAgentHandle::spawn(&dir_b, cit_b.clone(), &srv.base_url, safe_settings).await;

    agent_a.wait_for_upload_idle(Duration::from_secs(20)).await;
    agent_b.wait_for_upload_idle(Duration::from_secs(15)).await;

    let mut s2_b = Source2EngineSimulator::attach(&cit_b);

    agent_a.append_console_line("12/10 19:20:00 Lobby 777000111 for Match 990003 created");
    agent_b.append_console_line("12/10 19:20:00 Lobby 777000111 for Match 990003 created");

    // Wait for Player B to see Player A blocked under Public Safe Mode.
    let mut peer_a_id = None;
    for _ in 0..80 {
        let snap = agent_b.state().await;
        if let Some(p) = snap
            .match_state
            .peers
            .iter()
            .find(|p| p.hero_slug == "bookworm" && p.status == "Blocked: Unverified Upload")
        {
            peer_a_id = Some(p.peer_id.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let peer_a_id = peer_a_id.unwrap_or_else(|| {
        panic!(
            "Player B did not see bookworm Blocked: Unverified Upload\nLogs B:\n{}",
            agent_b.read_logs()
        )
    });

    // Deadlock loads map and reads vanilla bookworm while Player A is still untrusted.
    agent_b.append_console_line("12/10 19:20:02 [Client] Map: \"start\"");
    let (pre_mat, _, _) = s2_b.inspect_hero_visual_chain("bookworm");
    assert!(!pre_mat.starts_with("models/glamour/"));

    // Mid-match, Player B clicks Allow in Escape menu!
    agent_b
        .send_cmd(&UiCommand::SetPeerOverride {
            peer_id: peer_a_id,
            hidden: None,
            muted: None,
            trusted: Some(true),
        })
        .await;

    // Must download, mount, and HONESTLY report `missedWindow = true` + `Vanilla fallback`!
    let mut saw_late_after_allow = false;
    for _ in 0..80 {
        let snap = agent_b.state().await;
        if let Some(p) = snap.match_state.peers.iter().find(|p| p.hero_slug == "bookworm")
            && p.trusted
            && (p.status == "Vanilla fallback" || p.status == "Loaded")
        {
            assert!(
                p.missed_window && p.status == "Vanilla fallback",
                "mid-match Allow after bookworm.vmdl_c was already read MUST trigger LATE/Vanilla fallback! got status={} missed={}",
                p.status,
                p.missed_window
            );
            saw_late_after_allow = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(saw_late_after_allow);

    // Disconnect & Rejoin (with real `ConnectToAddress` + `CL: Connected to` lines before
    // `[Client] Map: "start"`) -> promotes to `Loaded` and serves Pudgy Paige on held handle!
    agent_b.append_console_line("12/10 19:20:20 Loading map \"dl_hideout\"");
    tokio::time::sleep(Duration::from_millis(200)).await;
    agent_b.append_console_line(
        "12/10 19:20:21 CCitadelClientGCSystem::ConnectToAddress( =[A:1:83559427:52896] )",
    );
    agent_b.append_console_line(
        "12/10 19:20:21 [Client] CL:  Connected to '=[A:1:83559427:52896]'",
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    agent_b.append_console_line("12/10 19:20:22 [Client] Map: \"start\"");
    tokio::time::sleep(Duration::from_millis(250)).await;

    let snap_rejoin = agent_b.state().await;
    let p_rejoin = snap_rejoin
        .match_state
        .peers
        .iter()
        .find(|p| p.hero_slug == "bookworm")
        .unwrap();
    assert_eq!(p_rejoin.status, "Loaded");
    assert!(!p_rejoin.missed_window);

    let (rejoin_mat, rejoin_var, rejoin_tex) = s2_b.inspect_hero_visual_chain("bookworm");
    assert!(rejoin_mat.starts_with("models/glamour/bookworm/r"));
    assert_eq!(rejoin_var, "mod_pudgy_paige");
    assert_eq!(rejoin_tex, Some(0xDD));

    s2_b.close_all_handles();
    let _ = agent_a.shutdown_clean().await;
    let _ = agent_b.shutdown_clean().await;
    drop(srv);
    let _ = std::fs::remove_dir_all(&base);
}

// ---------------------------------------------------------------------------
// Scenario 4: Real Platform Launcher Lifecycle (`glamour-launch.sh` / `glamour-launch.ps1`)
// ---------------------------------------------------------------------------

#[test]
fn e2e_real_platform_launcher_mounts_verifies_vpk_and_cleans_up() {
    if !live_vfs_supported() {
        eprintln!("[real_e2e] skipping launcher lifecycle test: live VFS unavailable");
        return;
    }

    let base = unique_e2e_dir("launcher_lifecycle");
    let cit = build_synthetic_citadel_dir(&base, &["atlas", "nano"]);
    let cfg = base.join("config");
    let state_dir = base.join("state");
    let cache_dir = base.join("cache");
    let local_app_data = base.join("localappdata");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&state_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();
    std::fs::create_dir_all(&local_app_data).unwrap();

    let agent_bin = PathBuf::from(env!("CARGO_BIN_EXE_glamour-agent"));
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let marker_file = base.join("mock_game_verified.txt");
    let free_port = pick_free_port();

    #[cfg(target_os = "linux")]
    {
        let launcher = repo_root.join("launcher/glamour-launch.sh");
        let mock_game = base.join("mock_deadlock.sh");
        let script = format!(
            "#!/usr/bin/env bash\n\
             set -euo pipefail\n\
             grep -q 'citadel/glamour' '{}'\n\
             test -s '{}'\n\
             test -s '{}'\n\
             printf '%s\\n' \"$*\" > '{}'\n",
            cit.join("gameinfo.gi").display(),
            cit.join("glamour/pak01_dir.vpk").display(),
            cit.join("glamour/pak01_001.vpk").display(),
            marker_file.display(),
        );
        std::fs::write(&mock_game, script).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&mock_game, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let status = Command::new(&launcher)
            .arg(&mock_game)
            .arg("-novid")
            .env("DEADLOCK_CITADEL_DIR", &cit)
            .env("GLAMOUR_CONFIG_DIR", &cfg)
            .env("GLAMOUR_AGENT_BIN", &agent_bin)
            .env("GLAMOUR_BRIDGE_PORT", free_port.to_string())
            .env("GLAMOUR_NO_DESKTOP", "1")
            .env("XDG_STATE_HOME", &state_dir)
            .env("XDG_CACHE_HOME", &cache_dir)
            .status()
            .expect("run glamour-launch.sh");
        assert!(status.success(), "glamour-launch.sh failed: {status}");
    }

    #[cfg(target_os = "windows")]
    {
        let launcher_cmd = repo_root.join("launcher/glamour-launch.cmd");
        let mock_game = base.join("mock_deadlock.cmd");
        let script = format!(
            "@echo off\r\n\
             findstr /C:\"citadel/glamour\" \"{}\" >nul || exit /b 11\r\n\
             if not exist \"{}\" exit /b 12\r\n\
             if not exist \"{}\" exit /b 13\r\n\
             echo %* > \"{}\"\r\n",
            cit.join("gameinfo.gi").display(),
            cit.join("glamour\\pak01_dir.vpk").display(),
            cit.join("glamour\\pak01_001.vpk").display(),
            marker_file.display(),
        );
        std::fs::write(&mock_game, script).unwrap();
        let status = Command::new("cmd.exe")
            .args(["/d", "/c", &launcher_cmd.to_string_lossy(), &mock_game.to_string_lossy(), "-novid"])
            .env("DEADLOCK_CITADEL_DIR", &cit)
            .env("GLAMOUR_CONFIG_DIR", &cfg)
            .env("GLAMOUR_AGENT_BIN", &agent_bin)
            .env("GLAMOUR_BRIDGE_PORT", free_port.to_string())
            .env("GLAMOUR_NO_DESKTOP", "1")
            .env("LOCALAPPDATA", &local_app_data)
            .status()
            .expect("run glamour-launch.cmd");
        assert!(status.success(), "glamour-launch.cmd failed: {status}");
    }

    let args_seen = std::fs::read_to_string(&marker_file)
        .expect("mock game must have verified mounted VPKs and written marker");
    assert!(
        args_seen.contains("-condebug") && args_seen.contains("-novid"),
        "launcher must pass -condebug and preserve user flags; got: {args_seen:?}"
    );
    let restored_gi = std::fs::read_to_string(cit.join("gameinfo.gi")).unwrap();
    assert!(
        !restored_gi.contains("citadel/glamour"),
        "launcher must cleanly restore gameinfo.gi on game exit"
    );
    let _ = std::fs::remove_dir_all(&base);
}

// ---------------------------------------------------------------------------
// Scenario 5: Windows DirectMaterialized Static Mode Honesty (cross-platform engine test)
// ---------------------------------------------------------------------------

#[test]
fn e2e_direct_materialized_mode_never_lies_with_loaded_status() {
    let base = unique_e2e_dir("direct_honesty");
    let cit = build_synthetic_citadel_dir(&base, &["atlas", "nano"]);
    std::fs::write(
        cit.join("addons/pak01_dir.vpk"),
        build_hero_mod_vpk("nano", "local", 0x77, Some(3800)),
    ).unwrap();
    let stock = Arc::new(VpkArchive::open(cit.join("pak01_dir.vpk")).unwrap());
    let settings = GlamourSettings {
        vanilla_when_peer_unmodded: true,
        allow_stranger_uploads: true,
        allow_stranger_custom_skins: true,
        allow_stranger_custom_audio: true,
        ..Default::default()
    };
    let cfg_path = base.join("settings.json");
    settings.save(&cfg_path).unwrap();

    let engine = glamour_agent::engine::GlamourEngine::initialize(
        glamour_agent::identity::DeviceIdentity::generate(),
        stock,
        &cit.join("addons"),
        &base.join("library"),
        cfg_path,
        base.join("cache"),
        BTreeMap::new(),
        false,
    )
    .unwrap();
    engine.set_mount_mode("direct");

    let local = engine.bank.active_hero_state("nano").unwrap();
    assert!(local.files.keys().any(|p| p.ends_with(".vsnd_c")));
    assert!(local.files.keys().any(|p| p.ends_with(".vmdl_c")));
    let _ = engine.on_match_found("direct_match_1".into());
    let mod_vpk = build_hero_mod_vpk("nano", "mod_direct_test", 0xEE, None);
    let sha = glamour_agent::identity::sha256_hex(&mod_vpk);
    let mut mods = BTreeMap::new();
    mods.insert(
        "nano".into(),
        glamour_agent::config::HeroModDescriptor {
            hero_slug: "nano".into(),
            slice_sha256: sha.clone(),
            source: "r2".into(),
            gb_mod_id: None,
            gb_file_id: None,
            download_url: Some(format!("/v1/slices/{sha}")),
            display_name: "Direct Mode Test Skin".into(),
            byte_size: mod_vpk.len() as u64,
            has_visuals: true,
            has_audio: false,
            nsfw: false,
            verified_sfw: true,
            audio_layer: None,
            report_count: None,
        },
    );
    let queued = engine.process_room_state(
        &[glamour_agent::config::PeerStateWire {
            device_id: "peer_direct_test".into(),
            roster_heroes: vec!["nano".into()],
            confirmed_hero: Some("nano".into()),
            mods,
        }],
        Instant::now() + Duration::from_secs(3),
    );
    assert!(queued.is_empty());
    assert!(!engine.apply_downloaded_peer_mod("nano", &sha, &mod_vpk).unwrap());
    let out = base.join("direct");
    glamour_vfs::windows_mount::materialize_compact_fallback(&engine.bank, &out).unwrap();
    let disk = VpkArchive::open(out.join("pak01_dir.vpk")).unwrap();
    for (path, bytes) in &local.files {
        assert_eq!(disk.read_entry(path).unwrap().as_slice(), bytes.as_slice(), "{path}");
    }
    assert!(!base.join("cache/active_peers.json").exists());

    let snap = engine.snapshot();
    let peer = snap
        .match_state
        .peers
        .iter()
        .find(|p| p.hero_slug == "nano")
        .expect("nano peer entry");
    assert_eq!(
        peer.status, "Static Mode (Needs WinFsp)",
        "DirectMaterialized fallback must NEVER lie with green 'Loaded'"
    );
    assert!(!peer.missed_window);

    engine.clear_crash_sentinel();
    let _ = std::fs::remove_dir_all(&base);
}

// ---------------------------------------------------------------------------
// Scenario 6: Real Deadlock Stock VPK (46 Heroes) + Real Local Mod via Real `workerd`
// (Runs automatically when local Deadlock install + wrangler exist; skipped in Steam-less CI)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_real_deadlock_46_heroes_and_real_local_mod_two_binaries_through_wrangler() {
    if !live_vfs_supported() {
        return;
    }
    let strict = std::env::var("GLAMOUR_REQUIRE_FIXTURES").as_deref() == Ok("1");
    let stock_path = if strict {
        glamour_vrf::env_test_vpk_path("GLAMOUR_TEST_STOCK_VPK")
    } else {
        glamour_vrf::discover_stock_vpk_path()
    };
    let Some(real_stock_dir_vpk) = stock_path else {
        assert!(!strict, "missing GLAMOUR_TEST_STOCK_VPK");
        eprintln!("[real_e2e] skipping real Deadlock 46-hero E2E: local Deadlock install not found");
        return;
    };
    let real_citadel = real_stock_dir_vpk.parent().unwrap();
    let real_addons = real_citadel.join("addons");
    // A size-only search can silently select a HUD or sound pack. Require an
    // inline hero model with a remapped material and texture chain.
    let stock = VpkArchive::open(&real_stock_dir_vpk).unwrap();
    let catalog = glamour_vrf::hero_catalog::HeroCatalog::from_stock_vpk(&stock).unwrap();
    let mut candidates: Vec<_> = std::fs::read_dir(&real_addons)
        .into_iter().flatten().flatten().map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "vpk")
            && p.metadata().is_ok_and(|m| m.len() < 64 * 1024 * 1024))
        .collect();
    candidates.sort();
    if strict {
        candidates.push(glamour_vrf::env_test_vpk_path("GLAMOUR_TEST_FULL_MOD")
            .expect("missing GLAMOUR_TEST_FULL_MOD"));
    }
    let candidate = candidates.into_iter().find_map(|path| {
        let vpk = VpkArchive::open(&path).ok()?;
        if vpk.entries.values().any(|e| e.archive_index != VPK_INLINE_ARCHIVE) {
            return None;
        }
        let hero = catalog.heroes.values().find(|h| {
            h.roots.model_vmdl_c.as_ref().is_some_and(|model| vpk.contains(model))
        })?;
        let roots = glamour_vrf::remap::HeroRootPaths {
            hero_soundevents_c: None,
            vo_soundevents_c: None,
            ..hero.roots.clone()
        };
        let bundle = glamour_vrf::remap::remap_with_catalog(&stock, &vpk, &roots, 0, Some(&catalog)).ok()?;
        // Ability and weapon roots have their own texture chains outside the body model.
        let mut paths = vec![roots.model_vmdl_c?];
        paths.extend(bundle.files.keys().filter(|p| {
            p.starts_with("models/abilities/") || p.starts_with("models/weapons/")
        }).cloned());
        (bundle.materials_slotted > 0 && bundle.textures_slotted > 0)
            .then_some((path, roots.slug, paths, bundle.materials_slotted, bundle.textures_slotted))
    });
    let Some((real_mod_vpk, hero_slug, mut paths, materials, textures)) = candidate else {
        assert!(!strict, "no compatible model with materials and textures to check");
        eprintln!("[real_e2e] skipping real Deadlock test: no compatible model with materials and textures");
        return;
    };
    eprintln!("[real_e2e] checking {hero_slug} with {materials} materials and {textures} textures");

    let base = unique_e2e_dir("real_deadlock_46");
    let Some(srv) = try_start_real_wrangler(&base).await else {
        let _ = std::fs::remove_dir_all(&base);
        return;
    };

    // Build TWO isolated temp citadel dirs that symlink (read-only!) the real stock pak01_*.vpk
    // so we NEVER touch the user's live Deadlock gameinfo.gi, console.log, or glamour mount!
    let setup_isolated_real_citadel = |player_dir: &Path, with_mod: bool| -> PathBuf {
        let cit = player_dir.join("citadel");
        std::fs::create_dir_all(cit.join("addons")).unwrap();
        std::fs::write(cit.join("gameinfo.gi"), SAMPLE_GAMEINFO_GI).unwrap();
        std::fs::write(cit.join("console.log"), "12/10 19:00:00 boot\n").unwrap();
        for entry in std::fs::read_dir(real_citadel).unwrap().flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if name_str.starts_with("pak01_") && name_str.ends_with(".vpk") {
                #[cfg(unix)]
                std::os::unix::fs::symlink(entry.path(), cit.join(name_str)).unwrap();
                #[cfg(windows)]
                std::fs::hard_link(entry.path(), cit.join(name_str))
                    .or_else(|_| std::fs::copy(entry.path(), cit.join(name_str)).map(|_| ()))
                    .unwrap();
            }
        }
        if with_mod {
            #[cfg(unix)]
            std::os::unix::fs::symlink(&real_mod_vpk, cit.join("addons/pak01_dir.vpk")).unwrap();
            #[cfg(windows)]
            std::fs::copy(&real_mod_vpk, cit.join("addons/pak01_dir.vpk")).unwrap();
        }
        cit
    };

    let dir_a = base.join("player_a");
    let dir_b = base.join("player_b");
    let cit_a = setup_isolated_real_citadel(&dir_a, true);
    let cit_b = setup_isolated_real_citadel(&dir_b, false);
    // Optional separate sound pack for the same hero, including large VO sets.
    let audio_pack = glamour_vrf::env_test_vpk_path("GLAMOUR_TEST_PEER_AUDIO_VPK");
    if let Some(path) = &audio_pack {
        std::fs::copy(path, cit_a.join("addons/pak02_dir.vpk")).unwrap();
    } else {
        eprintln!("Skipping optional GLAMOUR_TEST_PEER_AUDIO_VPK");
    }

    let trusted = GlamourSettings {
        allow_stranger_uploads: true,
        allow_stranger_custom_skins: true,
        allow_stranger_custom_audio: true,
        max_download_wait_ms: 6000,
        ..Default::default()
    };
    let agent_a = RealAgentHandle::spawn(&dir_a, cit_a.clone(), &srv.base_url, trusted.clone()).await;
    let agent_b = RealAgentHandle::spawn(&dir_b, cit_b.clone(), &srv.base_url, trusted).await;

    let snap_a0 = agent_a.state().await;
    assert!(
        snap_a0.local_heroes.len() >= 20,
        "real Deadlock install should expose full hero catalog (got {})",
        snap_a0.local_heroes.len()
    );
    assert!(snap_a0.local_heroes.iter().any(|h|
        h.slug == hero_slug && h.active_skin_mod_id.is_some()
    ), "expected an active {hero_slug} skin from {}", real_mod_vpk.display());

    agent_a.wait_for_upload_idle(Duration::from_secs(45)).await;
    agent_b.wait_for_upload_idle(Duration::from_secs(15)).await;

    let mut s2_b = Source2EngineSimulator::attach(&cit_b);
    let audio_plan = audio_pack.as_ref().map(|path| {
        let hero = &catalog.heroes[&hero_slug];
        let plan = glamour_vrf::sound_switch::HeroSoundSlotPlan::build_lazy_for_catalog(
            &stock, &catalog, &hero_slug, hero.roots.hero_soundevents_c.as_deref().unwrap(), 4,
        ).unwrap();
        for script in std::iter::once(&plan).chain(plan.voice.as_deref()) {
            // The engine can read these before the room exists.
            assert_eq!(s2_b.dir_vpk.read_entry(&script.soundevents_path_c).unwrap(), script.compiled_soundevents);
        }
        (plan, VpkArchive::open(path).unwrap())
    });

    {
        agent_a.append_console_line("12/10 19:25:00 Lobby 888000111 for Match 990004 created");
        agent_b.append_console_line("12/10 19:25:00 Lobby 888000111 for Match 990004 created");
        tokio::time::sleep(Duration::from_millis(500)).await;
        agent_a
            .send_cmd(&UiCommand::ReportRoster {
                local_hero_slug: Some(hero_slug.clone()),
                players: vec![RosterPlayerReport {
                    hero_slug: hero_slug.clone(),
                    player_name: "RealDeadlockPeer".into(),
                    is_local: true,
                    team: "ally".into(),
                }],
            })
            .await;

        let mut synced = false;
        for _ in 0..if audio_plan.is_some() { 600 } else { 160 } {
            let snap = agent_b.state().await;
            if let Some(p) = snap.match_state.peers.iter().find(|p| p.hero_slug == hero_slug)
                && p.status == "Loaded"
                && (audio_plan.is_none() || p.audio_status.as_deref() == Some("Loaded"))
            {
                synced = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            synced,
            "Player B failed to sync real Deadlock mod for '{hero_slug}' ({}) through real wrangler!\nLogs A:\n{}\nLogs B:\n{}",
            real_mod_vpk.display(),
            agent_a.read_logs(),
            agent_b.read_logs()
        );

        // Follow every generated dependency on the held handle. A valid
        // model header alone does not detect missing materials or textures.
        let prefix = format!("models/glamour/{hero_slug}/r");
        let mut seen = std::collections::BTreeSet::new();
        while let Some(path) = paths.pop() {
            if !seen.insert(path.clone()) {
                continue;
            }
            let vrf = s2_b.read_vrf_on_held_handle(&path);
            for entry in vrf.rerl_entries().unwrap() {
                if entry.path.starts_with(&prefix) {
                    paths.push(format!("{}_c", entry.path.trim_end_matches("_c")));
                }
            }
        }
        assert_eq!(seen.iter().filter(|p| p.starts_with(&prefix) && p.ends_with(".vmat_c")).count(), materials);
        assert_eq!(seen.iter().filter(|p| p.ends_with(".vtex_c")).count(), textures);

        if let Some((plan, pack)) = audio_plan {
            let generation = agent_b.state().await.sound_gen;
            let (clips, count) = plan.materialize_mod_overrides(generation, &pack).unwrap();
            assert!(count > 0, "expected audio matching {hero_slug}");
            let policy = glamour_safety::validator::SafetyPolicy::default();
            for (slot, raw) in clips {
                let clean = glamour_safety::audio_cdr::disarm_vsnd_bytes(
                    &raw,
                    glamour_vrf::sound_switch::max_sound_slot_payload_bytes(&slot),
                    policy.max_loop_audio_duration_secs.max(policy.max_audio_duration_secs),
                ).unwrap();
                // Also exercise a cached r0 path when the match uses another generation.
                let cue = slot.rsplit('/').next().unwrap();
                for path in [&slot, &format!("sounds/glamour/{hero_slug}/r0/{cue}")] {
                    let entry = s2_b.dir_vpk.get(path).unwrap().clone();
                    assert!(entry.preload.is_empty());
                    assert!(clean.len() <= entry.entry_length as usize);
                    let chunk = s2_b.open_chunk_held(entry.archive_index);
                    chunk.seek(SeekFrom::Start(entry.entry_offset.into())).unwrap();
                    let mut bytes = vec![0u8; clean.len()];
                    chunk.read_exact(&mut bytes).unwrap();
                    assert!(bytes == clean, "wrong clip in {path}");
                }
            }
            eprintln!("[real_e2e] verified {count} peer clips in active and cached slots");
        }
    }

    s2_b.close_all_handles();
    let _ = agent_a.shutdown_clean().await;
    let _ = agent_b.shutdown_clean().await;
    drop(srv);
    let _ = std::fs::remove_dir_all(&base);
}

// ---------------------------------------------------------------------------
// Scenario 7: Orphaned KV `r2Stored: true` with Missing R2 Object Self-Heals & Syncs
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_real_agents_orphaned_kv_r2_stored_self_heals_and_syncs_to_peer() {
    if !live_vfs_supported() {
        eprintln!("[real_e2e] skipping: live VFS (FUSE3/WinFsp) unavailable on this host");
        return;
    }

    let base = unique_e2e_dir("orphan_kv_r2");
    let persist_dir = base.join("wrangler_state");
    let Some(srv1) = try_start_real_wrangler_at(persist_dir.clone()).await else {
        eprintln!("[real_e2e] skipping: server/node_modules/.bin/wrangler unavailable");
        let _ = std::fs::remove_dir_all(&base);
        return;
    };

    let dir_a = base.join("player_a");
    let dir_b = base.join("player_b");
    let cit_a = build_synthetic_citadel_dir(&dir_a, SYNTHETIC_HEROES);
    let cit_b = build_synthetic_citadel_dir(&dir_b, SYNTHETIC_HEROES);

    std::fs::write(
        cit_a.join("addons/pak01_dir.vpk"),
        build_hero_mod_vpk("nano", "mod_orphan_self_heal", 0xC4, None),
    )
    .unwrap();

    let trusted_settings = GlamourSettings {
        allow_stranger_uploads: true,
        allow_stranger_custom_skins: true,
        allow_stranger_custom_audio: true,
        max_download_wait_ms: 4000,
        ..Default::default()
    };

    // Phase 1: Player A uploads `nano` slice into local R2 + KV (`r2Stored: true`).
    let agent_a1 =
        RealAgentHandle::spawn(&dir_a, cit_a.clone(), &srv1.base_url, trusted_settings.clone())
            .await;
    agent_a1.wait_for_upload_idle(Duration::from_secs(20)).await;

    let published = agent_a1.published().await;
    let nano_desc = published
        .get("nano")
        .expect("Player A should have published nano descriptor");
    let slice_sha = nano_desc.slice_sha256.clone();

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let head1 = http
        .head(format!("{}/v1/slices/{slice_sha}", srv1.base_url))
        .send()
        .await
        .expect("HEAD slice before wipe");
    assert_eq!(
        head1.status(),
        reqwest::StatusCode::OK,
        "slice must exist in R2 after initial upload"
    );

    let _ = agent_a1.shutdown_clean().await;
    drop(srv1);

    // Phase 2: Delete ONLY local R2 persistence (`v3/r2`) while keeping KV (`v3/kv`) intact!
    // This reproduces the exact orphaned KV (`r2Stored: true`) state after a bucket rename.
    let kv_dir = persist_dir.join("v3/kv");
    let r2_dir = persist_dir.join("v3/r2");
    assert!(
        kv_dir.exists(),
        "expected Miniflare KV persistence at {}",
        kv_dir.display()
    );
    assert!(
        r2_dir.exists(),
        "expected Miniflare R2 persistence at {}",
        r2_dir.display()
    );
    std::fs::remove_dir_all(&r2_dir).expect("remove local R2 persistence directory");

    let srv2 = try_start_real_wrangler_at(persist_dir.clone())
        .await
        .expect("restart wrangler with preserved KV and wiped R2");

    // Confirm R2 returns 404 AND `/v1/resolve-hash` verifies R2 existence -> `{ found: false }`!
    let head_missing = http
        .head(format!("{}/v1/slices/{slice_sha}", srv2.base_url))
        .send()
        .await
        .expect("HEAD slice after R2 wipe");
    assert_eq!(
        head_missing.status(),
        reqwest::StatusCode::NOT_FOUND,
        "wiped R2 slice must return 404 before re-upload"
    );
    let resolve_resp = http
        .post(format!("{}/v1/resolve-hash", srv2.base_url))
        .json(&serde_json::json!({ "sha256": slice_sha }))
        .send()
        .await
        .expect("POST /v1/resolve-hash on orphaned KV");
    assert!(resolve_resp.status().is_success());
    let resolve_json: serde_json::Value = resolve_resp.json().await.unwrap();
    assert_eq!(
        resolve_json["found"], false,
        "orphaned KV r2Stored=true record with missing R2 object MUST return found=false, got: {resolve_json}"
    );

    // Phase 3: Restart Player A + spawn Player B against restarted server.
    // Player A must self-heal by re-uploading to R2, and Player B must load the modded VRF!
    let agent_a2 =
        RealAgentHandle::spawn(&dir_a, cit_a.clone(), &srv2.base_url, trusted_settings.clone())
            .await;
    let agent_b =
        RealAgentHandle::spawn(&dir_b, cit_b.clone(), &srv2.base_url, trusted_settings).await;

    agent_a2.wait_for_upload_idle(Duration::from_secs(20)).await;
    agent_b.wait_for_upload_idle(Duration::from_secs(15)).await;

    let head_healed = http
        .head(format!("{}/v1/slices/{slice_sha}", srv2.base_url))
        .send()
        .await
        .expect("HEAD slice after self-heal");
    assert_eq!(
        head_healed.status(),
        reqwest::StatusCode::OK,
        "Player A must self-heal missing R2 object via re-upload\nLogs A:\n{}",
        agent_a2.read_logs()
    );

    let mut s2_b = Source2EngineSimulator::attach(&cit_b);
    agent_a2.append_console_line("12/10 19:40:00 Lobby 911000111 for Match 990007 created");
    agent_b.append_console_line("12/10 19:40:00 Lobby 911000111 for Match 990007 created");
    tokio::time::sleep(Duration::from_millis(400)).await;
    agent_a2.append_console_line("12/10 19:40:01 [Client] Map: \"start\"");
    agent_b.append_console_line("12/10 19:40:01 [Client] Map: \"start\"");

    let (b_mat, b_var, b_tex) = s2_b.inspect_hero_visual_chain("nano");
    assert!(
        b_mat.starts_with("models/glamour/nano/r"),
        "Player B must load self-healed nano skin! got mat={b_mat}\nLogs A:\n{}\nLogs B:\n{}",
        agent_a2.read_logs(),
        agent_b.read_logs()
    );
    assert_eq!(b_var, "mod_orphan_self_heal");
    assert_eq!(b_tex, Some(0xC4));

    let snap_b = agent_b.state().await;
    let peer_nano = snap_b
        .match_state
        .peers
        .iter()
        .find(|p| p.hero_slug == "nano")
        .expect("nano peer record");
    assert_eq!(peer_nano.status, "Loaded");
    assert!(!peer_nano.missed_window);

    s2_b.close_all_handles();
    let _ = agent_a2.shutdown_clean().await;
    let _ = agent_b.shutdown_clean().await;
    drop(srv2);
    let _ = std::fs::remove_dir_all(&base);
}

// ---------------------------------------------------------------------------
// Scenario 8: Late-Mounted Peer Audio Rotates `sound_gen` & Serves Modded Audio Live
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_real_agents_late_peer_audio_rotates_sound_gen_and_serves_modded_audio() {
    if !live_vfs_supported() {
        eprintln!("[real_e2e] skipping: live VFS (FUSE3/WinFsp) unavailable on this host");
        return;
    }

    let base = unique_e2e_dir("late_audio_gen");
    let Some(srv) = try_start_real_wrangler(&base).await else {
        eprintln!("[real_e2e] skipping: server/node_modules/.bin/wrangler unavailable");
        let _ = std::fs::remove_dir_all(&base);
        return;
    };

    let dir_a = base.join("player_a");
    let dir_b = base.join("player_b");
    let cit_a = build_synthetic_citadel_dir(&dir_a, SYNTHETIC_HEROES);
    let cit_b = build_synthetic_citadel_dir(&dir_b, SYNTHETIC_HEROES);

    // Player A installs a `nano` visual + audio mod (distinct PCM16 amplitude 4400 vs stock 1100).
    std::fs::write(
        cit_a.join("addons/pak01_dir.vpk"),
        build_hero_mod_vpk("nano", "mod_late_audio_calico", 0xAE, Some(4400)),
    )
    .unwrap();

    // Player B starts in Public Safe Mode so Player A's mod mounts LATE mid-match after Allow!
    let safe_settings = GlamourSettings {
        allow_stranger_uploads: false,
        max_download_wait_ms: 3000,
        ..Default::default()
    };
    let agent_a =
        RealAgentHandle::spawn(&dir_a, cit_a.clone(), &srv.base_url, safe_settings.clone()).await;
    let agent_b =
        RealAgentHandle::spawn(&dir_b, cit_b.clone(), &srv.base_url, safe_settings).await;

    agent_a.wait_for_upload_idle(Duration::from_secs(20)).await;
    agent_b.wait_for_upload_idle(Duration::from_secs(15)).await;

    let mut s2_b = Source2EngineSimulator::attach(&cit_b);

    agent_a.append_console_line("12/10 19:50:00 Lobby 922000111 for Match 990008 created");
    agent_b.append_console_line("12/10 19:50:00 Lobby 922000111 for Match 990008 created");

    let mut peer_a_id = None;
    for _ in 0..80 {
        let snap = agent_b.state().await;
        if let Some(p) = snap
            .match_state
            .peers
            .iter()
            .find(|p| p.hero_slug == "nano" && p.status == "Blocked: Unverified Upload")
        {
            peer_a_id = Some(p.peer_id.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let peer_a_id = peer_a_id.unwrap_or_else(|| {
        panic!(
            "Player B did not see nano Blocked: Unverified Upload\nLogs B:\n{}",
            agent_b.read_logs()
        )
    });

    // The map keeps the initial vanilla audio generation.
    agent_b.append_console_line("12/10 19:50:02 [Client] Map: \"start\"");
    tokio::time::sleep(Duration::from_millis(150)).await;

    let snap_before = agent_b.state().await;
    let gen_before = snap_before.sound_gen;
    assert_eq!(gen_before, 0, "unchanged match start must keep r0");

    let r1_sample = s2_b.inspect_hero_audio_sample("nano", gen_before);
    assert_eq!(
        r1_sample, 1100,
        "before allowing peer, r{gen_before} nano audio must serve vanilla PCM16 (1100)"
    );

    // Mid-match, Player B clicks Allow on Player A -> downloads & mounts late peer audio!
    agent_b
        .send_cmd(&UiCommand::SetPeerOverride {
            peer_id: peer_a_id,
            hidden: None,
            muted: None,
            trusted: Some(true),
        })
        .await;

    let mut gen_after = gen_before;
    for _ in 0..100 {
        let snap = agent_b.state().await;
        if let Some(p) = snap.match_state.peers.iter().find(|p| p.hero_slug == "nano")
            && p.trusted
            && (p.status == "Loaded" || p.status == "Vanilla fallback")
            && snap.sound_gen != gen_before
        {
            gen_after = snap.sound_gen;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_ne!(
        gen_after,
        gen_before,
        "late peer audio mount MUST rotate sound_gen so soundsystem.dll switches off cached r{gen_before}!\nLogs B:\n{}",
        agent_b.read_logs()
    );
    assert_eq!(
        gen_after,
        (gen_before + 1) % 4,
        "sound_gen should advance cleanly by 1"
    );

    // Reading `nano` audio at the NEW generation on the EXACT SAME HELD OS HANDLE must immediately
    // serve Player A's modded PCM16 audio (4400) with ZERO rejoin!
    let new_gen_sample = s2_b.inspect_hero_audio_sample("nano", gen_after);
    assert_eq!(
        new_gen_sample, 4400,
        "late-mounted peer audio MUST serve modded PCM16 (4400) on rotated r{gen_after} immediately!"
    );

    // Unmodded heroes (e.g. `atlas`) must still serve clean vanilla audio (1100) on rotated `r{gen_after}`!
    let atlas_sample = s2_b.inspect_hero_audio_sample("atlas", gen_after);
    assert_eq!(
        atlas_sample, 1100,
        "unmodded hero audio on rotated r{gen_after} must still serve vanilla PCM16 (1100)"
    );

    s2_b.close_all_handles();
    let _ = agent_a.shutdown_clean().await;
    let _ = agent_b.shutdown_clean().await;
    drop(srv);
    let _ = std::fs::remove_dir_all(&base);
}
