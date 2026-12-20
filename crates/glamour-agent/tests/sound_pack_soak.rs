//! Replay one launch per test. Source 2 can keep a header across matches and
//! reopen the same path for its stream long after a pack or peer has changed.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use glamour_agent::config::{GlamourSettings, HeroModDescriptor, PeerStateWire};
use glamour_agent::engine::GlamourEngine;
use glamour_agent::identity::{DeviceIdentity, sha256_hex};
use glamour_safety::audio_cdr::check_vsnd_stream;
use glamour_vfs::layout::LOCAL_AUDIO;
use glamour_vrf::kv3_ast::{Kv3Document, Kv3Value};
use glamour_vrf::vpk::{
    VPK_INLINE_ARCHIVE, VpkArchive, VpkDirSpec, build_vpk_v2_dir, crc32, normalize_path,
};
use glamour_vrf::vrf::VrfResource;

const HERO: &str = "familiar";
const CUE: &str = "vo_sm_1740.vsnd";

fn fixture(var: &str) -> Option<PathBuf> {
    let path = glamour_vrf::env_test_vpk_path(var);
    if path.is_none() {
        assert!(
            std::env::var("GLAMOUR_REQUIRE_FIXTURES").as_deref() != Ok("1"),
            "missing {var}"
        );
        eprintln!("Skipping replay, missing {var}");
    }
    path
}

fn link(source: &Path, dest: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(source.canonicalize().unwrap(), dest).unwrap();
    #[cfg(not(unix))]
    fs::copy(source, dest).unwrap();
}

#[derive(PartialEq)]
struct Header {
    format: String,
    fields: [Kv3Value; 4],
}

fn header(raw: &[u8]) -> Option<Header> {
    let end = u32::from_le_bytes(raw.get(..4)?.try_into().ok()?) as usize;
    let resource = VrfResource::parse(raw.get(..end)?).ok()?;
    let ctrl = resource.blocks.iter().find(|b| &b.tag == b"CTRL")?;
    let doc = Kv3Document::parse(&ctrl.data).ok()?;
    let sound = doc.root.get("m_vSound")?;
    Some(Header {
        format: sound.get("m_nFormat")?.as_str()?.into(),
        fields: [
            "m_nRate",
            "m_nChannels",
            "m_nSampleCount",
            "m_nStreamingSize",
        ]
        .map(|k| sound.get(k).map_or(Kv3Value::Null, |n| n.value.clone())),
    })
}

#[derive(Default)]
struct Ledger {
    first: BTreeMap<String, (String, Option<Header>)>,
    changed: BTreeMap<String, BTreeSet<String>>,
    invalid: BTreeMap<String, String>,
    rejected_stock: usize,
    skin: Option<BTreeSet<String>>,
}

impl Ledger {
    fn record(&mut self, path: &str, raw: &[u8], engine: &GlamourEngine, idx: usize) {
        let now = if path.ends_with(".vsnd_c") {
            if let Err(e) = check_vsnd_stream(raw)
                && !self.invalid.contains_key(path)
            {
                // Diagnose a stock rejection separately from any change made by the mount.
                if let Some(source) = engine.bank.chunks[idx].vanilla_stock_paths.get(path) {
                    let stock = engine.stock.read_entry(source).unwrap();
                    if raw.starts_with(&stock)
                        && raw[stock.len()..].iter().all(|&v| v == 0)
                        && check_vsnd_stream(&stock).is_err()
                    {
                        self.rejected_stock += 1;
                    }
                }
                self.invalid.insert(path.into(), e);
            }
            header(raw)
        } else {
            None
        };
        let digest = sha256_hex(raw);
        let Some((initial, old)) = self.first.get(path) else {
            self.first.insert(path.into(), (digest, now));
            return;
        };
        if *initial == digest && *old == now {
            return;
        }
        let kind = match (old, now) {
            (Some(a), Some(b)) if a.format != b.format => {
                format!("{} header, {} bytes", a.format, b.format)
            }
            (Some(a), Some(b)) if *a != b => format!("{} header changed", a.format),
            (Some(a), Some(_)) => format!("{} stream changed", a.format),
            _ => format!("{} bytes", path.rsplit('.').next().unwrap()),
        };
        self.changed.entry(kind).or_default().insert(path.into());
    }

    fn record_skin(&mut self, paths: BTreeSet<String>) {
        if let Some(first) = &self.skin {
            for path in first.symmetric_difference(&paths) {
                self.changed
                    .entry("skin path changed".into())
                    .or_default()
                    .insert(path.clone());
            }
        } else {
            assert!(paths.iter().any(|p| p.ends_with(".vmat_c")));
            assert!(paths.iter().any(|p| p.ends_with(".vtex_c")));
            self.skin = Some(paths);
        }
    }

    fn finish(&self, started: Instant) {
        let counts: BTreeMap<_, _> = self.changed.iter().map(|(k, v)| (k, v.len())).collect();
        let paths: BTreeSet<_> = self.changed.values().flatten().collect();
        let summary = format!(
            "{} in {:.2?}: {} of {} paths changed {counts:?}, {} rejected paths ({} also rejected directly from stock)",
            std::thread::current().name().unwrap(),
            started.elapsed(),
            paths.len(),
            self.first.len(),
            self.invalid.len(),
            self.rejected_stock
        );
        assert!(
            paths.is_empty() && self.invalid.is_empty(),
            "{summary}, examples {:?}, invalid {:?}",
            paths.iter().take(5).collect::<Vec<_>>(),
            self.invalid.iter().take(5).collect::<Vec<_>>()
        );
        eprintln!("{summary}");
    }
}

struct Peer {
    state: PeerStateWire,
    bytes: Vec<u8>,
}

impl Peer {
    fn new(id: &str, files: impl IntoIterator<Item = (String, Vec<u8>)>, skin: bool) -> Self {
        let mut entries = Vec::new();
        let mut data = Vec::new();
        for (path, bytes) in files {
            entries.push(VpkDirSpec {
                path,
                crc32: crc32(&bytes),
                archive_index: VPK_INLINE_ARCHIVE,
                entry_offset: data.len() as u32,
                entry_length: bytes.len() as u32,
            });
            data.extend_from_slice(&bytes);
        }
        let bytes = build_vpk_v2_dir(&entries, &data).unwrap();
        let sha = sha256_hex(&bytes);
        let descriptor = HeroModDescriptor {
            hero_slug: HERO.into(),
            source: "r2".into(),
            download_url: Some(format!("/v1/slices/{sha}")),
            slice_sha256: sha,
            display_name: "Rem".into(),
            byte_size: bytes.len() as u64,
            has_visuals: skin,
            has_audio: !skin,
            verified_sfw: true,
            nsfw: false,
            gb_mod_id: None,
            gb_file_id: None,
            audio_layer: None,
            report_count: None,
        };
        let state = PeerStateWire {
            device_id: id.into(),
            confirmed_hero: Some(HERO.into()),
            roster_heroes: vec![HERO.into()],
            mods: BTreeMap::from([(HERO.into(), descriptor)]),
        };
        Self { state, bytes }
    }

    fn mount(&self, engine: &GlamourEngine) {
        let request = engine.process_room_state(
            std::slice::from_ref(&self.state),
            Instant::now() + Duration::from_secs(5),
        );
        assert!(!request.is_empty());
        let desc = &self.state.mods[HERO];
        assert!(
            engine
                .apply_downloaded_peer_mod(HERO, &desc.slice_sha256, &self.bytes)
                .unwrap()
        );
        let active = engine.bank.active_hero_state(HERO).unwrap();
        let suffix = if desc.has_visuals {
            ".vmdl_c"
        } else {
            ".vsnd_c"
        };
        assert!(active.files.keys().any(|p| p.ends_with(suffix)));
    }
}

fn visual(path: &str) -> bool {
    [".vmdl_c", ".vmesh_c", ".vmat_c", ".vtex_c"]
        .iter()
        .any(|ext| path.ends_with(ext))
}

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

struct Session {
    engine: Arc<GlamourEngine>,
    packs: Vec<String>,
    publishers: [String; 3],
    paths: BTreeSet<String>,
    effects: Vec<String>,
    ledger: Ledger,
}

impl Session {
    fn replay(pack_count: usize, run: impl FnOnce(&mut Self)) {
        let started = Instant::now();
        let Some(stock) = fixture("GLAMOUR_TEST_STOCK_VPK") else {
            return;
        };
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-fixtures")
            .join(DeviceIdentity::generate().device_id);
        let library = root.join("library");
        let addons = root.join("addons");
        fs::create_dir_all(&library).unwrap();
        fs::create_dir_all(&addons).unwrap();
        let _scratch = Scratch(root.clone());
        let mut files = Vec::new();
        for var in ["GLAMOUR_TEST_SOUND_PACK", "GLAMOUR_TEST_SOUND_PACK_B"]
            .iter()
            .take(pack_count)
        {
            let Some(source) = fixture(var) else { return };
            let file = library.join(format!("pak0{}_dir.vpk", files.len() + 1));
            link(&source, &file);
            files.push(file);
        }
        let publishers = std::array::from_fn(|_| DeviceIdentity::generate().device_id);
        let settings = root.join("settings.json");
        GlamourSettings {
            trusted_peers: publishers.iter().cloned().collect(),
            local_audio_pack: Some("vanilla".into()),
            ..Default::default()
        }
        .save(&settings)
        .unwrap();
        let engine = GlamourEngine::initialize(
            DeviceIdentity::generate(),
            Arc::new(VpkArchive::open(stock).unwrap()),
            &addons,
            &library,
            settings,
            root.join("cache"),
            BTreeMap::new(),
            false,
        )
        .unwrap();
        let lib = engine.local_library_snapshot();
        let mut paths = BTreeSet::new();
        let mut packs = Vec::new();
        for file in files {
            let pack = lib
                .universal_packs
                .iter()
                .find(|p| p.source_vpk_path == file)
                .unwrap();
            packs.push(pack.pack_id.clone());
            let clips = lib.archives[&file]
                .entries
                .keys()
                .filter(|p| p.ends_with(".vsnd_c"));
            // Sample sorted paths before any reads. Keep all sampled paths across rotations.
            paths.extend(clips.clone().step_by(16).cloned());
            paths.extend(
                clips
                    .filter(|p| p.starts_with("sounds/ui/"))
                    .take(8)
                    .cloned(),
            );
            assert!(paths.len() > 100);
        }
        drop(lib);
        let plan = &engine.sound_plans[HERO];
        let voice = plan.voice.as_ref().unwrap();
        let directory = VpkArchive::from_bytes(engine.bank.dir_vpk_bytes.as_ref().clone()).unwrap();
        let events = directory.read_entry(&voice.soundevents_path_c).unwrap();
        let refs: BTreeSet<_> = VrfResource::parse(&events)
            .unwrap()
            .kv3_strings_in(b"DATA")
            .unwrap()
            .iter()
            .map(|s| normalize_path(s))
            .filter(|s| {
                s.starts_with("sounds/glamour/familiar/")
                    && s.trim_end_matches("_c").ends_with(".vsnd")
            })
            .map(|s| format!("{}_c", s.trim_end_matches("_c")))
            .collect();
        let probe = format!("/{CUE}_c");
        assert!(refs.iter().any(|p| p.ends_with(&probe)));
        paths.extend(
            refs.iter()
                .step_by(8)
                .chain(refs.iter().filter(|p| p.ends_with(&probe)))
                .cloned(),
        );
        drop(directory);
        let mut effects: Vec<_> = plan.stem_to_stock_c.keys().cloned().collect();
        effects.sort();
        assert!(!effects.is_empty());
        let mut session = Self {
            engine,
            packs,
            publishers,
            paths,
            effects,
            ledger: Ledger::default(),
        };
        run(&mut session);
        session.ledger.finish(started);
    }

    fn select(&self, pack: usize, enabled: bool) {
        self.engine
            .select_global_pack(&self.packs[pack], enabled, Some("audio"))
            .unwrap();
    }

    fn audio_peers(&self, source: &VpkArchive) -> Vec<Peer> {
        let plan = &self.engine.sound_plans[HERO];
        let voice = &plan.voice.as_ref().unwrap().stem_to_stock_c[CUE];
        let effect = &plan.stem_to_stock_c[&self.effects[0]];
        // Give each publisher a different real recording at the same two cues.
        let mut seen = BTreeSet::new();
        let peers: Vec<_> = source
            .entries
            .values()
            .filter(|e| {
                e.path.ends_with(".vsnd_c") && e.entry_length < 128 * 1024 && seen.insert(e.crc32)
            })
            .zip(&self.publishers)
            .map(|(entry, id)| {
                let clip = source.read_entry(&entry.path).unwrap();
                Peer::new(
                    id,
                    [(voice.clone(), clip.clone()), (effect.clone(), clip)],
                    false,
                )
            })
            .collect();
        assert_eq!(peers.len(), 3);
        peers
    }

    fn start(&self, n: usize) {
        // on_match_found calls begin_match_visual_reads and reset_audio_read_tracker.
        self.engine.on_match_found(format!("soak-{n}"));
        self.engine.bank.release_match_handshake();
    }

    fn play(&mut self) {
        let generation = self.engine.sound_gen();
        self.paths.extend(
            self.effects
                .iter()
                .map(|stem| format!("sounds/glamour/{HERO}/r{generation}/{stem}_c")),
        );
        let root = self
            .engine
            .catalog
            .get(HERO)
            .unwrap()
            .roots
            .model_vmdl_c
            .as_ref()
            .unwrap();
        let mut visuals = BTreeSet::from([root.clone()]);
        if let Some(active) = self.engine.bank.active_hero_state(HERO) {
            visuals.extend(active.files.keys().filter(|p| visual(p)).cloned());
        }
        self.paths.extend(visuals.iter().cloned());
        let mut references = BTreeSet::new();
        for path in &self.paths {
            let slug = if path.starts_with("sounds/") && !path.starts_with("sounds/glamour/") {
                LOCAL_AUDIO
            } else {
                HERO
            };
            let (idx, slot) = self
                .engine
                .bank
                .locate_slot(slug, path)
                .unwrap_or_else(|| panic!("missing {path}"));
            assert_eq!(slot.preload_len, 0);
            let raw = self
                .engine
                .bank
                .read_chunk(idx, slot.offset, slot.length as usize);
            assert_eq!(raw.len(), slot.length as usize, "{path}");
            self.ledger.record(path, &raw, &self.engine, idx);
            if visuals.contains(path) && !path.ends_with(".vtex_c") {
                for entry in VrfResource::parse(&raw).unwrap().rerl_entries().unwrap() {
                    let asset = format!("{}_c", normalize_path(&entry.path).trim_end_matches("_c"));
                    if asset.starts_with("models/glamour/") {
                        references.insert(asset);
                    }
                }
            }
        }
        if visuals.len() > 1 || self.ledger.skin.is_some() {
            assert!(!references.is_empty());
            assert!(references.is_subset(&visuals));
            self.ledger.record_skin(visuals);
        }
    }
}

#[test]
fn same_pack_with_rescans() {
    Session::replay(1, |s| {
        s.select(0, true);
        for n in 1..=6 {
            if n > 1 {
                s.engine.rescan_local_library().unwrap();
            }
            s.start(n);
            s.play();
            s.engine.on_match_ended();
        }
    });
}

#[test]
fn enable_after_menu_reads() {
    Session::replay(1, |s| {
        s.play();
        s.select(0, true);
        s.play();
        s.start(1);
        s.play();
        s.engine.on_match_ended();
    });
}

#[test]
fn pack_a_then_b_then_off() {
    Session::replay(2, |s| {
        for n in 1..=6 {
            match n {
                1 => s.select(0, true),
                3 => s.select(1, true),
                5 => s.select(1, false),
                _ => {}
            }
            s.start(n);
            s.play();
            s.engine.on_match_ended();
        }
    });
}

#[test]
fn alternating_late_and_early_peer_audio() {
    let Some(source) = fixture("GLAMOUR_TEST_PEER_SLICE") else {
        return;
    };
    Session::replay(1, |s| {
        let peers = s.audio_peers(&VpkArchive::open(source).unwrap());
        s.select(0, true);
        for n in 1..=8 {
            s.start(n);
            if n % 2 == 1 {
                s.play();
            }
            peers[0].mount(&s.engine);
            s.play();
            s.engine.on_match_ended();
        }
    });
}

#[test]
fn same_peer_skin() {
    let Some(source) = fixture("GLAMOUR_TEST_PEER_SLICE") else {
        return;
    };
    Session::replay(0, |s| {
        let archive = VpkArchive::open(source).unwrap();
        let files = archive
            .entries
            .keys()
            .filter(|p| visual(p))
            .map(|p| (p.clone(), archive.read_entry(p).unwrap()));
        let peer = Peer::new(&s.publishers[0], files, true);
        for n in 1..=6 {
            s.start(n);
            peer.mount(&s.engine);
            s.play();
            s.engine.on_match_ended();
        }
        assert!(s.ledger.skin.is_some());
    });
}

#[test]
fn three_peers_same_hero() {
    let Some(source) = fixture("GLAMOUR_TEST_PEER_SLICE") else {
        return;
    };
    Session::replay(0, |s| {
        let peers = s.audio_peers(&VpkArchive::open(source).unwrap());
        for n in 1..=6 {
            s.start(n);
            peers[(n - 1) % 3].mount(&s.engine);
            s.play();
            s.engine.on_match_ended();
        }
    });
}
