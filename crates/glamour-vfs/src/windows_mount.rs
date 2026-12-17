//! Windows virtual VPK mount lifecycle: dynamic-loaded WinFsp v2.2 non-cached live mount
//! with automatic zero-privilege direct-file fallback and RAII teardown.
//!
//! Primary path on Windows:
//! 1. Prepares `<citadel_dir>/glamour` (cleaning any stale reparse point/junction or generated
//!    `pak01_*.vpk` leftovers while preserving unrelated user files).
//! 2. Dynamically loads `winfsp-x64.dll` via `winfsp_fs::WinFspMountHandle::mount` with
//!    `FileInfoTimeout = 0` (100% non-cached direct I/O) and verifies reads on `pak01_dir.vpk`
//!    plus the first virtual hero chunk (`pak01_001.vpk`).
//!
//! Automatic zero-privilege fallback (`DirectMaterialized`):
//! - If WinFsp is not installed, fails to mount/probe, or `<citadel_dir>/glamour` already contains
//!   unrelated user files or locked VPKs, a compact, self-contained `pak01_dir.vpk` (all inline
//!   `0x7FFF`) is materialized directly into `<citadel_dir>/glamour/pak01_dir.vpk`.
//! - Only static inline files (Panorama UI, patched soundstack, and multi-gen soundevents for
//!   heroes with active SFX/VO overrides) plus active modded hero assets are packed, keeping disk
//!   footprint compact (~1-35 MiB instead of ~1 GiB of sparse/zero chunks) while letting unmodded
//!   heroes fall through cleanly to stock `citadel/pak01_dir.vpk`.

use std::collections::{BTreeMap, HashSet};
use std::fs::File;
#[cfg(any(windows, test))]
use std::io::Read;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(windows)]
use std::time::Duration;

use glamour_vrf::vpk::{
    VPK_INLINE_ARCHIVE, VpkArchive, VpkDirSpec, build_vpk_v2_dir, crc32, normalize_path,
};
use glamour_vrf::vrf::VrfResource;

use crate::layout::{
    VirtualSlot, VirtualVpkBank, extract_sfx_slot_gen, extract_vo_slot_gen, is_vo_soundevent_path,
    normalize_slug,
};
use crate::webdav::{LoopbackWebDavHandle, spawn_loopback_webdav};
use crate::winfsp_fs::WinFspMountHandle;
use crate::{Error, Result};

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);
#[cfg(any(windows, test))]
const CHUNK_PROBE_READ_BYTES: usize = 64;

/// Active mount strategy selected by `WindowsMountSession::mount`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsMountMode {
    /// Live hot-swappable WinFsp v2.2 non-cached virtual filesystem mount.
    WinFsp,
    /// Live hot-swappable loopback WebDAV symlink via Windows `WebClient` (`mrxdav.sys`).
    LoopbackWebDav { port: u16, unc_target: String },
    /// Zero-privilege direct-file fallback: compact self-contained `pak01_dir.vpk` on disk.
    DirectMaterialized,
}

/// Summary returned by `materialize_compact_fallback`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaterializedReport {
    pub dir_vpk_path: PathBuf,
    pub dir_vpk_bytes: u64,
    pub entry_count: usize,
    pub active_heroes: usize,
    pub static_entries: usize,
    pub active_mod_entries: usize,
}

/// RAII Windows virtual VPK mount handle (`<citadel_dir>/glamour`).
///
/// Dropping this session cleanly stops the WinFsp volume (in `WinFsp` mode), removes the WebDAV
/// symlink + stops the loopback server (in `LoopbackWebDav` mode), or removes only Glamour-generated
/// `pak01_*.vpk` files (in `DirectMaterialized` mode, never deleting unrelated user files).
pub struct WindowsMountSession {
    mountpoint: PathBuf,
    mode: WindowsMountMode,
    bank: Arc<VirtualVpkBank>,
    winfsp: Option<WinFspMountHandle>,
    dav: Option<LoopbackWebDavHandle>,
    fallback_reason: Option<String>,
    materialized_files: Vec<PathBuf>,
    torn_down: bool,
}

impl WindowsMountSession {
    /// Mounts `<citadel_dir>/glamour` using WinFsp v2.2 non-cached direct I/O when installed on
    /// Windows, automatically falling back to `DirectMaterialized` when WinFsp is absent or
    /// unavailable.
    pub fn mount(bank: Arc<VirtualVpkBank>, citadel_dir: impl AsRef<Path>) -> Result<Self> {
        #[cfg(windows)]
        {
            let mountpoint = citadel_dir.as_ref().join("glamour");
            let prep = prepare_mountpoint_for_mount(&mountpoint)?;
            match prep {
                PrepareOutcome::ExistingUserFiles { locked_glamour_file } => {
                    let (dir_vpk_path, reason) = if let Some(detail) = locked_glamour_file {
                        materialize_or_reuse_locked(&bank, &mountpoint, &detail)?
                    } else {
                        let report = materialize_compact_fallback(&bank, &mountpoint)?;
                        (
                            report.dir_vpk_path,
                            "mountpoint contains existing non-glamour files; using direct-file fallback"
                                .into(),
                        )
                    };
                    return Ok(Self {
                        mountpoint,
                        mode: WindowsMountMode::DirectMaterialized,
                        bank,
                        winfsp: None,
                        dav: None,
                        fallback_reason: Some(reason),
                        materialized_files: vec![dir_vpk_path],
                        torn_down: false,
                    });
                }
                PrepareOutcome::LockedGlamourFiles(detail) => {
                    let (dir_vpk_path, reason) =
                        materialize_or_reuse_locked(&bank, &mountpoint, &detail)?;
                    return Ok(Self {
                        mountpoint,
                        mode: WindowsMountMode::DirectMaterialized,
                        bank,
                        winfsp: None,
                        dav: None,
                        fallback_reason: Some(reason),
                        materialized_files: vec![dir_vpk_path],
                        torn_down: false,
                    });
                }
                PrepareOutcome::Clean => {}
            }

            match WinFspMountHandle::mount(Arc::clone(&bank), &mountpoint) {
                Ok(handle) => Ok(Self {
                    mountpoint,
                    mode: WindowsMountMode::WinFsp,
                    bank,
                    winfsp: Some(handle),
                    dav: None,
                    fallback_reason: None,
                    materialized_files: Vec::new(),
                    torn_down: false,
                }),
                Err(reason) => {
                    let report = materialize_compact_fallback(&bank, &mountpoint)?;
                    Ok(Self {
                        mountpoint,
                        mode: WindowsMountMode::DirectMaterialized,
                        bank,
                        winfsp: None,
                        dav: None,
                        fallback_reason: Some(reason),
                        materialized_files: vec![report.dir_vpk_path],
                        torn_down: false,
                    })
                }
            }
        }
        #[cfg(not(windows))]
        {
            let mountpoint = citadel_dir.as_ref().join("glamour");
            let prep = prepare_mountpoint_for_mount(&mountpoint)?;
            let (dir_vpk_path, fallback_reason) = match prep {
                PrepareOutcome::ExistingUserFiles { locked_glamour_file } => {
                    if let Some(detail) = locked_glamour_file {
                        materialize_or_reuse_locked(&bank, &mountpoint, &detail)?
                    } else {
                        let report = materialize_compact_fallback(&bank, &mountpoint)?;
                        (
                            report.dir_vpk_path,
                            "mountpoint contains existing non-glamour files; using direct-file fallback"
                                .to_string(),
                        )
                    }
                }
                PrepareOutcome::LockedGlamourFiles(detail) => {
                    materialize_or_reuse_locked(&bank, &mountpoint, &detail)?
                }
                PrepareOutcome::Clean => {
                    let report = materialize_compact_fallback(&bank, &mountpoint)?;
                    (
                        report.dir_vpk_path,
                        "WinFsp live mount driver is only available on Windows".to_string(),
                    )
                }
            };
            Ok(Self {
                mountpoint,
                mode: WindowsMountMode::DirectMaterialized,
                bank,
                winfsp: None,
                dav: None,
                fallback_reason: Some(fallback_reason),
                materialized_files: vec![dir_vpk_path],
                torn_down: false,
            })
        }
    }

    /// Directly materializes `<citadel_dir>/glamour/pak01_dir.vpk` without attempting WinFsp/WebDAV.
    pub fn mount_direct_fallback(
        bank: Arc<VirtualVpkBank>,
        citadel_dir: impl AsRef<Path>,
    ) -> Result<Self> {
        let mountpoint = citadel_dir.as_ref().join("glamour");
        let prep = prepare_mountpoint_for_mount(&mountpoint)?;
        let (dir_vpk_path, fallback_reason) = match prep {
            PrepareOutcome::LockedGlamourFiles(detail)
            | PrepareOutcome::ExistingUserFiles {
                locked_glamour_file: Some(detail),
            } => materialize_or_reuse_locked(&bank, &mountpoint, &detail)?,
            PrepareOutcome::Clean
            | PrepareOutcome::ExistingUserFiles {
                locked_glamour_file: None,
            } => {
                let report = materialize_compact_fallback(&bank, &mountpoint)?;
                (
                    report.dir_vpk_path,
                    "direct-file fallback requested".to_string(),
                )
            }
        };
        Ok(Self {
            mountpoint,
            mode: WindowsMountMode::DirectMaterialized,
            bank,
            winfsp: None,
            dav: None,
            fallback_reason: Some(fallback_reason),
            materialized_files: vec![dir_vpk_path],
            torn_down: false,
        })
    }

    /// Internal platform-agnostic mount orchestrator allowing deterministic unit tests of both
    /// `LoopbackWebDav` success and automatic fallback on any OS.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn mount_with_connector<F>(
        bank: Arc<VirtualVpkBank>,
        citadel_dir: &Path,
        connector: F,
    ) -> Result<Self>
    where
        F: FnOnce(&Path, &str, u64) -> std::result::Result<(), String>,
    {
        Self::mount_with_probe_connector(bank, citadel_dir, |mp, unc, dir_len, _| {
            connector(mp, unc, dir_len)
        })
    }

    #[cfg_attr(windows, allow(dead_code))]
    pub(crate) fn mount_with_probe_connector<F>(
        bank: Arc<VirtualVpkBank>,
        citadel_dir: &Path,
        connector: F,
    ) -> Result<Self>
    where
        F: FnOnce(&Path, &str, u64, Option<(&str, u64)>) -> std::result::Result<(), String>,
    {
        let mountpoint = citadel_dir.join("glamour");
        let prep = prepare_mountpoint_for_mount(&mountpoint)?;

        match prep {
            PrepareOutcome::ExistingUserFiles { locked_glamour_file } => {
                let (dir_vpk_path, reason) = if let Some(detail) = locked_glamour_file {
                    materialize_or_reuse_locked(&bank, &mountpoint, &detail)?
                } else {
                    let report = materialize_compact_fallback(&bank, &mountpoint)?;
                    (
                        report.dir_vpk_path,
                        "mountpoint contains existing non-glamour files; using direct-file fallback"
                            .into(),
                    )
                };
                return Ok(Self {
                    mountpoint,
                    mode: WindowsMountMode::DirectMaterialized,
                    bank,
                    winfsp: None,
                    dav: None,
                    fallback_reason: Some(reason),
                    materialized_files: vec![dir_vpk_path],
                    torn_down: false,
                });
            }
            PrepareOutcome::LockedGlamourFiles(detail) => {
                let (dir_vpk_path, reason) =
                    materialize_or_reuse_locked(&bank, &mountpoint, &detail)?;
                return Ok(Self {
                    mountpoint,
                    mode: WindowsMountMode::DirectMaterialized,
                    bank,
                    winfsp: None,
                    dav: None,
                    fallback_reason: Some(reason),
                    materialized_files: vec![dir_vpk_path],
                    torn_down: false,
                });
            }
            PrepareOutcome::Clean => {}
        }

        let dav = spawn_loopback_webdav(Arc::clone(&bank), 0)?;
        let port = dav.addr.port();
        let unc_target = dav.unc_glamour_dir();
        let expected_dir_len = bank.dir_vpk_bytes.len() as u64;
        let first_chunk = bank
            .chunks
            .iter()
            .find(|c| c.total_size > 0)
            .map(|c| (c.file_name.as_str(), c.total_size));

        match connector(&mountpoint, &unc_target, expected_dir_len, first_chunk) {
            Ok(()) => {
                // Clear read tracker and log entries caused by the startup probe.
                bank.clear_probe_read_state();
                Ok(Self {
                    mountpoint,
                    mode: WindowsMountMode::LoopbackWebDav { port, unc_target },
                    bank,
                    winfsp: None,
                    dav: Some(dav),
                    fallback_reason: None,
                    materialized_files: Vec::new(),
                    torn_down: false,
                })
            }
            Err(reason) => {
                dav.stop();
                bank.clear_probe_read_state();
                let report = materialize_compact_fallback(&bank, &mountpoint)?;
                Ok(Self {
                    mountpoint,
                    mode: WindowsMountMode::DirectMaterialized,
                    bank,
                    winfsp: None,
                    dav: None,
                    fallback_reason: Some(reason),
                    materialized_files: vec![report.dir_vpk_path],
                    torn_down: false,
                })
            }
        }
    }

    pub fn mode(&self) -> &WindowsMountMode {
        &self.mode
    }

    pub fn mountpoint(&self) -> &Path {
        &self.mountpoint
    }

    pub fn fallback_reason(&self) -> Option<&str> {
        self.fallback_reason.as_deref()
    }

    /// Re-materializes `pak01_dir.vpk` atomically when running in `DirectMaterialized` mode.
    /// Returns `Ok(None)` in `WinFsp` and `LoopbackWebDav` modes (which already hot-swap live).
    ///
    /// Safe to call repeatedly across solo swaps and peer updates; if Deadlock holds a
    /// sharing lock on `pak01_dir.vpk` on Windows, cleans up the unique temp file and
    /// returns a clean non-fatal `Err(Error::Io(...))` while leaving the existing file intact.
    pub fn refresh_materialized(&mut self) -> Result<Option<MaterializedReport>> {
        if self.torn_down || self.mode != WindowsMountMode::DirectMaterialized {
            return Ok(None);
        }
        let report = materialize_compact_fallback(&self.bank, &self.mountpoint)?;
        if !self.materialized_files.contains(&report.dir_vpk_path) {
            self.materialized_files.push(report.dir_vpk_path.clone());
        }
        Ok(Some(report))
    }

    /// Cleanly tears down the mount (idempotent; also invoked automatically on `Drop`).
    pub fn teardown(&mut self) {
        if self.torn_down {
            return;
        }
        self.torn_down = true;

        match self.mode {
            WindowsMountMode::WinFsp => {
                if let Some(mut winfsp) = self.winfsp.take() {
                    winfsp.stop();
                }
            }
            WindowsMountMode::LoopbackWebDav { .. } => {
                // Remove symlink FIRST before stopping the loopback WebDAV server.
                let _ = remove_dir_symlink(&self.mountpoint);
                if let Some(dav) = self.dav.take() {
                    dav.stop();
                }
            }
            WindowsMountMode::DirectMaterialized => {
                for path in &self.materialized_files {
                    let _ = std::fs::remove_file(path);
                }
                if let Ok(entries) = std::fs::read_dir(&self.mountpoint) {
                    for entry in entries.flatten() {
                        let name = entry.file_name();
                        if let Some(name_str) = name.to_str()
                            && is_glamour_temp_vpk_name(name_str)
                            && entry.file_type().is_ok_and(|ft| ft.is_file())
                        {
                            let _ = std::fs::remove_file(entry.path());
                        }
                    }
                }
                // Only removes the directory if it is completely empty (preserves any user files).
                let _ = std::fs::remove_dir(&self.mountpoint);
            }
        }
    }
}

impl Drop for WindowsMountSession {
    fn drop(&mut self) {
        self.teardown();
    }
}

/// Builds and atomically writes a compact, self-contained VPK v2 `pak01_dir.vpk` (all inline
/// `0x7FFF` entries) into `target_dir`:
/// - Always includes static inline UI/soundstack files embedded in `bank.dir_vpk_bytes`.
/// - Includes active modded hero models/materials/textures/audio extracted from `bank` with exact
///   unpadded byte lengths.
/// - Preserves multi-gen `.vsndevts_c` for heroes with active SFX (`sfx_gen`) OR active VO
///   (`vo_gen`), unaffected by visual `model_gen` updates, and packs vanilla fallback cues for
///   both `r0` (initial ConVar) and the active audio generation while omitting unmodded heroes
///   so they fall through cleanly to stock Deadlock VPKs.
pub fn materialize_compact_fallback(
    bank: &VirtualVpkBank,
    target_dir: impl AsRef<Path>,
) -> Result<MaterializedReport> {
    let target_dir = target_dir.as_ref();
    let inline_static = extract_inline_entries_from_vpk_bytes(&bank.dir_vpk_bytes)?;
    let mut active_mod_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    bank.materialize_local_audio(&mut active_mod_files)?;
    let mut heroes_with_active_sfx: HashSet<String> = HashSet::new();
    let mut heroes_with_active_vo: HashSet<String> = HashSet::new();
    let mut active_heroes = 0usize;

    for chunk in bank.primary_chunks() {
        let Some(hero_state) = bank.active_hero_state(&chunk.slug) else {
            continue;
        };
        active_heroes += 1;

        let mut has_active_sfx = false;
        let mut has_active_vo = false;
        let mut active_sfx_gens: HashSet<u8> = HashSet::new();
        let mut active_vo_gens: HashSet<u8> = HashSet::new();

        for (path, bytes) in hero_state.files {
            if let Some(g) = extract_sfx_slot_gen(&path) {
                has_active_sfx = true;
                active_sfx_gens.insert(g);
            } else if let Some(g) = extract_vo_slot_gen(&path) {
                has_active_vo = true;
                active_vo_gens.insert(g);
            } else if is_vo_soundevent_path(&path, bank.vo_soundevent_path(&chunk.slug)) {
                has_active_vo = true;
            } else if path.ends_with(".vsndevts_c") {
                has_active_sfx = true;
            }
            active_mod_files.insert(path, (*bytes).clone());
        }

        // If this hero has active multi-gen SFX overrides, include vanilla fallback SFX cues
        // for BOTH `r0` (initial ConVar before Panorama updates) AND `sfx_gen` (plus any
        // explicitly populated SFX gen) so unmodified ability cues stay audible without
        // bloating the compact VPK with unused generations.
        if has_active_sfx {
            heroes_with_active_sfx.insert(chunk.slug.clone());
            active_sfx_gens.insert(0);
            active_sfx_gens.insert(hero_state.sfx_gen);
            let sfx_prefixes: Vec<String> = active_sfx_gens
                .iter()
                .map(|g| format!("sounds/glamour/{}/r{g}/sfx_", chunk.slug))
                .collect();
            for (chunk_idx, part) in bank.hero_chunks(&chunk.slug) {
                for slot in &part.slots {
                    if !sfx_prefixes.iter().any(|p| slot.path.starts_with(p))
                        || active_mod_files.contains_key(&slot.path)
                        || !bank.has_vanilla_fallback(part, &slot.path)
                    {
                        continue;
                    }
                    if let Some(bytes) = read_exact_slot_bytes(bank, chunk_idx, slot) {
                        active_mod_files.insert(slot.path.clone(), bytes);
                    }
                }
            }
        }

        // If this hero has active VO overrides, record it so any inline VO `.vsndevts_c` is
        // preserved and pack vanilla VO fallback cues (if configured) for `r0` and `vo_gen`.
        if has_active_vo {
            heroes_with_active_vo.insert(chunk.slug.clone());
            active_vo_gens.insert(0);
            active_vo_gens.insert(hero_state.vo_gen);
            let vo_prefixes: Vec<String> = active_vo_gens
                .iter()
                .map(|g| format!("sounds/glamour/{}/r{g}/vo_", chunk.slug))
                .collect();
            for (chunk_idx, part) in bank.hero_chunks(&chunk.slug) {
                for slot in &part.slots {
                    if !vo_prefixes.iter().any(|p| slot.path.starts_with(p))
                        || active_mod_files.contains_key(&slot.path)
                        || !bank.has_vanilla_fallback(part, &slot.path)
                    {
                        continue;
                    }
                    if let Some(bytes) = read_exact_slot_bytes(bank, chunk_idx, slot) {
                        active_mod_files.insert(slot.path.clone(), bytes);
                    }
                }
            }
        }
    }

    let mut final_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut static_entries = 0usize;

    for (path, bytes) in inline_static {
        if path.ends_with(".vsndevts_c")
            && let Some(refs) = extract_glamour_sound_refs(&bytes)
        {
            let keep = (refs.has_sfx_refs && heroes_with_active_sfx.contains(&refs.slug))
                || (refs.has_vo_refs && heroes_with_active_vo.contains(&refs.slug))
                || (!refs.has_sfx_refs
                    && !refs.has_vo_refs
                    && (heroes_with_active_sfx.contains(&refs.slug)
                        || heroes_with_active_vo.contains(&refs.slug)));
            if !keep {
                continue;
            }
        }
        final_files.insert(path, bytes);
        static_entries += 1;
    }

    let active_mod_entries = active_mod_files.len();
    for (path, bytes) in active_mod_files {
        final_files.insert(path, bytes);
    }

    let mut dir_specs = Vec::with_capacity(final_files.len());
    let mut inline_data = Vec::new();
    for (path, bytes) in &final_files {
        let entry_offset = u32::try_from(inline_data.len()).map_err(|_| {
            Error::Layout("compact fallback inline VPK data exceeded 4 GiB".into())
        })?;
        let entry_length = u32::try_from(bytes.len()).map_err(|_| {
            Error::Layout(format!("compact fallback entry '{path}' exceeds 4 GiB"))
        })?;
        dir_specs.push(VpkDirSpec {
            path: path.clone(),
            crc32: crc32(bytes),
            archive_index: VPK_INLINE_ARCHIVE,
            entry_offset,
            entry_length,
        });
        inline_data.extend_from_slice(bytes);
    }

    let vpk_bytes = build_vpk_v2_dir(&dir_specs, &inline_data)?;

    std::fs::create_dir_all(target_dir)?;
    let dir_vpk_path = target_dir.join("pak01_dir.vpk");
    let tmp_path = unique_vpk_temp_path(target_dir);
    let write_res = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp_path)?;
        f.write_all(&vpk_bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e.into());
    }
    if let Err(e) = std::fs::rename(&tmp_path, &dir_vpk_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e.into());
    }

    Ok(MaterializedReport {
        dir_vpk_path,
        dir_vpk_bytes: vpk_bytes.len() as u64,
        entry_count: final_files.len(),
        active_heroes,
        static_entries,
        active_mod_entries,
    })
}

fn is_file_lock_or_sharing_error(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::PermissionDenied
        || matches!(err.raw_os_error(), Some(32 | 33))
}

fn materialize_or_reuse_locked(
    bank: &VirtualVpkBank,
    mountpoint: &Path,
    detail: &str,
) -> Result<(PathBuf, String)> {
    match materialize_compact_fallback(bank, mountpoint) {
        Ok(report) => Ok((
            report.dir_vpk_path,
            format!("existing glamour file is locked ({detail}); using direct-file fallback"),
        )),
        Err(Error::Io(e))
            if is_file_lock_or_sharing_error(&e) && mountpoint.join("pak01_dir.vpk").is_file() =>
        {
            Ok((
                mountpoint.join("pak01_dir.vpk"),
                format!(
                    "existing glamour file is locked ({detail}); reusing active pak01_dir.vpk ({e})"
                ),
            ))
        }
        Err(e) => Err(e),
    }
}

fn unique_vpk_temp_path(target_dir: &Path) -> PathBuf {
    let pid = std::process::id();
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    target_dir.join(format!("pak01_dir.vpk.tmp.{pid}.{seq}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PrepareOutcome {
    Clean,
    ExistingUserFiles { locked_glamour_file: Option<String> },
    LockedGlamourFiles(String),
}

#[cfg(target_os = "linux")]
fn try_unmount_stale_linux_fuse(mountpoint: &Path) {
    for bin in ["fusermount3", "fusermount"] {
        if std::process::Command::new(bin)
            .args(["-uz"])
            .arg(mountpoint)
            .status()
            .is_ok_and(|s| s.success())
        {
            return;
        }
    }
}

pub(crate) fn prepare_mountpoint_for_mount(mountpoint: &Path) -> Result<PrepareOutcome> {
    let meta = match std::fs::symlink_metadata(mountpoint) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(PrepareOutcome::Clean),
        #[cfg(target_os = "linux")]
        Err(e) if e.raw_os_error() == Some(107) => {
            // ENOTCONN: stale FUSE mount left behind by a crashed glamour-agent.
            try_unmount_stale_linux_fuse(mountpoint);
            match std::fs::symlink_metadata(mountpoint) {
                Ok(m) => m,
                Err(e2) if e2.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(PrepareOutcome::Clean);
                }
                Err(e2) => return Err(e2.into()),
            }
        }
        Err(e) => return Err(e.into()),
    };

    if is_symlink_or_reparse_point(&meta) {
        #[cfg(windows)]
        {
            // Fail closed on non-symlink or unreadable Windows reparse points (e.g. OneDrive
            // cloud folders, WOF, dedup): only remove reparse points whose target is positively
            // identified as a Glamour virtual mount.
            match std::fs::read_link(mountpoint) {
                Ok(target) if is_glamour_reparse_target(&target) => {}
                _ => {
                    return Ok(PrepareOutcome::ExistingUserFiles {
                        locked_glamour_file: None,
                    });
                }
            }
            if mountpoint.join("pak01_dir.vpk").is_file() {
                return Err(Error::Layout(format!(
                    "mountpoint '{}' is already served by an active Glamour virtual mount",
                    mountpoint.display()
                )));
            }
        }
        remove_dir_symlink(mountpoint)?;
        return Ok(PrepareOutcome::Clean);
    }

    if !meta.is_dir() {
        return Err(Error::Layout(format!(
            "mountpoint '{}' already exists and is not a directory or symlink",
            mountpoint.display()
        )));
    }

    // Clean only Glamour-generated `pak01_*.vpk` leftovers from a prior crashed session.
    let mut has_user_files = false;
    let mut locked_glamour_file: Option<String> = None;
    for entry in std::fs::read_dir(mountpoint)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            has_user_files = true;
            continue;
        };
        if is_glamour_generated_vpk_name(name_str)
            && entry.file_type().is_ok_and(|ft| ft.is_file())
        {
            if let Err(e) = std::fs::remove_file(entry.path())
                && locked_glamour_file.is_none()
            {
                locked_glamour_file = Some(format!("{name_str}: {e}"));
            }
        } else {
            has_user_files = true;
        }
    }

    if has_user_files {
        return Ok(PrepareOutcome::ExistingUserFiles {
            locked_glamour_file,
        });
    }
    if let Some(locked_msg) = locked_glamour_file {
        return Ok(PrepareOutcome::LockedGlamourFiles(locked_msg));
    }

    // Remove the directory only if it is now empty so `symlink_dir` can replace it cleanly.
    match std::fs::remove_dir(mountpoint) {
        Ok(()) => Ok(PrepareOutcome::Clean),
        Err(e) => Ok(PrepareOutcome::LockedGlamourFiles(format!(
            "directory busy: {e}"
        ))),
    }
}

/// Cleans any leftover Glamour (or legacy Synclock) virtual mount symlink or generated `pak01_*.vpk`
/// files under `<citadel_dir>/glamour` and `<citadel_dir>/synclock`, preserving any unrelated user files.
pub fn cleanup_glamour_mountpoint(citadel_dir: &Path) -> Result<()> {
    let mountpoint = citadel_dir.join("glamour");
    let _ = prepare_mountpoint_for_mount(&mountpoint)?;
    let legacy_mountpoint = citadel_dir.join("synclock");
    match std::fs::symlink_metadata(&legacy_mountpoint) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        _ => {
            let _ = prepare_mountpoint_for_mount(&legacy_mountpoint)?;
        }
    }
    Ok(())
}

fn strip_glamour_tmp_suffix(lower: &str) -> Option<&str> {
    if let Some(core) = lower.strip_suffix(".tmp") {
        return Some(core);
    }
    let (core, suffix) = lower.split_once(".tmp.")?;
    if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        Some(core)
    } else {
        None
    }
}

fn is_glamour_temp_vpk_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let Some(core) = strip_glamour_tmp_suffix(&lower) else {
        return false;
    };
    is_glamour_base_vpk_name(core)
}

fn is_glamour_base_vpk_name(lower: &str) -> bool {
    if lower == "pak01_dir.vpk" {
        return true;
    }
    if let Some(digits) = lower
        .strip_prefix("pak01_")
        .and_then(|s| s.strip_suffix(".vpk"))
    {
        return digits.len() == 3 && digits.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

fn is_glamour_generated_vpk_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let core = strip_glamour_tmp_suffix(&lower).unwrap_or(&lower);
    is_glamour_base_vpk_name(core)
}

#[cfg(any(windows, test))]
pub(crate) fn is_glamour_reparse_target(target: &Path) -> bool {
    let lower = target.to_string_lossy().to_ascii_lowercase();
    lower.contains(r"\device\volume{")
        || lower.contains("volume{")
        || lower.contains("127.0.0.1@")
        || lower.contains("localhost@")
        || lower.contains("winfsp")
}

fn is_symlink_or_reparse_point(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn remove_dir_symlink(path: &Path) -> std::io::Result<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if !is_symlink_or_reparse_point(&meta) {
        return Ok(());
    }
    #[cfg(windows)]
    {
        // On Windows, NTFS directory symlinks and WinFsp mount junctions have
        // FILE_ATTRIBUTE_DIRECTORY (`meta.is_dir()`) and require `remove_dir`, while file
        // symlinks require `remove_file`.
        if meta.is_dir() {
            std::fs::remove_dir(path).or_else(|_| std::fs::remove_file(path))
        } else {
            std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))
        }
    }
    #[cfg(not(windows))]
    {
        std::fs::remove_file(path)
    }
}

/// Verifies `dir/pak01_dir.vpk` metadata + size AND (when a virtual hero chunk exists)
/// opens and reads up to 64 bytes from `dir/<chunk_name>`.
///
/// On Windows this catches `WebClient` (`mrxdav.sys`) rejecting ~2 GiB chunks under the
/// default 50 MB `FileSizeLimitInBytes` cap before selecting `LoopbackWebDav`.
#[cfg(any(windows, test))]
pub(crate) fn probe_dir_and_chunk_read(
    dir: &Path,
    expected_dir_len: u64,
    chunk_probe: Option<(&str, u64)>,
) -> std::result::Result<(), String> {
    let dir_vpk = dir.join("pak01_dir.vpk");
    let meta = std::fs::metadata(&dir_vpk)
        .map_err(|e| format!("metadata({}) failed: {e}", dir_vpk.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", dir_vpk.display()));
    }
    if meta.len() != expected_dir_len {
        return Err(format!(
            "{} size mismatch: got {}, expected {expected_dir_len}",
            dir_vpk.display(),
            meta.len()
        ));
    }

    if let Some((chunk_name, chunk_size)) = chunk_probe {
        let chunk_path = dir.join(chunk_name);
        let chunk_meta = std::fs::metadata(&chunk_path)
            .map_err(|e| format!("metadata({}) failed: {e}", chunk_path.display()))?;
        if !chunk_meta.is_file() {
            return Err(format!("{} is not a regular file", chunk_path.display()));
        }
        if chunk_meta.len() != chunk_size {
            return Err(format!(
                "{} size mismatch: got {}, expected {chunk_size}",
                chunk_path.display(),
                chunk_meta.len()
            ));
        }

        let want = (chunk_size as usize).min(CHUNK_PROBE_READ_BYTES);
        if want > 0 {
            let mut f = File::open(&chunk_path).map_err(|e| {
                format!(
                    "open({}) failed ({chunk_size} bytes; virtual chunk could not be opened): {e}",
                    chunk_path.display()
                )
            })?;
            let mut buf = vec![0u8; want];
            let mut read_total = 0usize;
            while read_total < want {
                let n = f.read(&mut buf[read_total..]).map_err(|e| {
                    format!(
                        "read({}) failed after {read_total}/{want} bytes ({chunk_size} bytes; virtual chunk read failed): {e}",
                        chunk_path.display()
                    )
                })?;
                if n == 0 {
                    return Err(format!(
                        "short read on {}: got {read_total}/{want} bytes",
                        chunk_path.display()
                    ));
                }
                read_total += n;
            }
        }
    }

    Ok(())
}

#[cfg(windows)]
#[allow(dead_code)]
fn windows_webclient_preflight(chunk_probe: Option<(&str, u64)>) -> std::result::Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    // 1. Check WebClient service state quickly before invoking MUP so we avoid spawning a
    //    thread that can block for 45s inside Windows MUP when WebClient is disabled/stopped.
    if let Ok(out) = std::process::Command::new("sc.exe")
        .args(["query", "WebClient"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        let stdout = String::from_utf8_lossy(&out.stdout).to_ascii_uppercase();
        if out.status.success() && !stdout.contains("RUNNING") {
            return Err(
                "Windows WebClient (mrxdav.sys) service is not running; falling back to DirectMaterialized"
                    .into(),
            );
        }
    }

    // 2. Check WebClient FileSizeLimitInBytes against the virtual chunk size (default 50 MB).
    if let Some((chunk_name, chunk_size)) = chunk_probe
        && let Ok(out) = std::process::Command::new("reg.exe")
            .args([
                "query",
                r"HKLM\SYSTEM\CurrentControlSet\Services\WebClient\Parameters",
                "/v",
                "FileSizeLimitInBytes",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        && out.status.success()
    {
        let stdout = String::from_utf8_lossy(&out.stdout);
        if let Some(limit) = parse_reg_dword_value(&stdout, "FileSizeLimitInBytes")
            && limit < chunk_size
        {
            return Err(format!(
                "Windows WebClient FileSizeLimitInBytes ({limit} bytes) is smaller than virtual chunk {chunk_name} ({chunk_size} bytes); falling back to DirectMaterialized"
            ));
        }
    }

    Ok(())
}

#[cfg(any(windows, test))]
pub(crate) fn parse_reg_dword_value(reg_output: &str, value_name: &str) -> Option<u64> {
    for line in reg_output.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 3
            && parts[0].eq_ignore_ascii_case(value_name)
            && parts[1].eq_ignore_ascii_case("REG_DWORD")
        {
            let raw = parts[2];
            if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
                return u64::from_str_radix(hex, 16).ok();
            }
            return raw.parse::<u64>().ok();
        }
    }
    None
}

#[cfg(windows)]
#[allow(dead_code)]
fn windows_connect_webdav_symlink(
    mountpoint: &Path,
    unc_target: &str,
    expected_dir_vpk_len: u64,
    chunk_probe: Option<(&str, u64)>,
) -> std::result::Result<(), String> {
    windows_webclient_preflight(chunk_probe)?;

    probe_unc_dir_with_timeout(
        PathBuf::from(unc_target),
        expected_dir_vpk_len,
        chunk_probe.map(|(n, s)| (n.to_string(), s)),
        Duration::from_millis(2500),
    )?;

    std::os::windows::fs::symlink_dir(unc_target, mountpoint).map_err(|e| {
        format!(
            "symlink_dir({} -> {unc_target}) failed: {e} (enable Windows Developer Mode or run elevated for WebDAV hot-swap)",
            mountpoint.display()
        )
    })?;

    if let Err(reason) = probe_unc_dir_with_timeout(
        mountpoint.to_path_buf(),
        expected_dir_vpk_len,
        chunk_probe.map(|(n, s)| (n.to_string(), s)),
        Duration::from_millis(2500),
    ) {
        let _ = remove_dir_symlink(mountpoint);
        return Err(format!("symlink verification failed: {reason}"));
    }

    Ok(())
}

#[cfg(windows)]
#[allow(dead_code)]
fn probe_unc_dir_with_timeout(
    dir: PathBuf,
    expected_dir_len: u64,
    chunk_probe: Option<(String, u64)>,
    timeout: Duration,
) -> std::result::Result<(), String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let probe_dir = dir.clone();
    std::thread::Builder::new()
        .name("glamour-webdav-probe".into())
        .spawn(move || {
            let chunk_ref = chunk_probe.as_ref().map(|(n, s)| (n.as_str(), *s));
            let res = probe_dir_and_chunk_read(&probe_dir, expected_dir_len, chunk_ref);
            let _ = tx.send(res);
        })
        .map_err(|e| format!("failed to spawn WebClient UNC probe thread: {e}"))?;
    match rx.recv_timeout(timeout) {
        Ok(res) => res,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            eprintln!(
                "[glamour-vfs] WebClient UNC probe timed out after {}ms for {}",
                timeout.as_millis(),
                dir.display()
            );
            Err(format!(
                "WebClient UNC probe timed out after {}ms for {} (is Windows WebClient service responsive?)",
                timeout.as_millis(),
                dir.display()
            ))
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Err("WebClient UNC probe thread terminated unexpectedly".into())
        }
    }
}

fn read_exact_slot_bytes(
    bank: &VirtualVpkBank,
    chunk_idx: usize,
    slot: &VirtualSlot,
) -> Option<Vec<u8>> {
    if slot.length == 0 {
        return None;
    }
    bank.read_slot_exact_bytes(chunk_idx, &slot.path)
        .map(|arc| (*arc).clone())
}

struct GlamourSoundRefs {
    slug: String,
    has_sfx_refs: bool,
    has_vo_refs: bool,
}

fn extract_glamour_sound_refs(bytes: &[u8]) -> Option<GlamourSoundRefs> {
    let vrf = VrfResource::parse(bytes).ok()?;
    let strings = vrf.kv3_strings_in(b"DATA").ok()?;
    let mut found_slug: Option<String> = None;
    let mut has_sfx_refs = false;
    let mut has_vo_refs = false;

    for s in strings {
        let norm = normalize_path(&s);
        let Some(rest) = norm.strip_prefix("sounds/glamour/") else {
            continue;
        };
        let Some((slug_raw, after_slug)) = rest.split_once('/') else {
            continue;
        };
        let slug = normalize_slug(slug_raw);
        if slug.is_empty() {
            continue;
        }
        if found_slug.is_none() {
            found_slug = Some(slug);
        }
        if let Some((_, file_part)) = after_slug.split_once('/') {
            if file_part.starts_with("sfx_") {
                has_sfx_refs = true;
            } else if file_part.starts_with("vo_") {
                has_vo_refs = true;
            }
        }
    }

    found_slug.map(|slug| GlamourSoundRefs {
        slug,
        has_sfx_refs,
        has_vo_refs,
    })
}

/// Parses an in-memory VPK v1/v2 `_dir.vpk` binary via `glamour_vrf::vpk::VpkArchive::from_bytes`
/// and returns every inline (`0x7FFF`) entry.
fn extract_inline_entries_from_vpk_bytes(raw: &[u8]) -> Result<BTreeMap<String, Vec<u8>>> {
    let archive = VpkArchive::from_bytes(raw.to_vec())?;
    let mut inline_entries = BTreeMap::new();
    for (path, entry) in archive.entries {
        if entry.archive_index == VPK_INLINE_ARCHIVE {
            inline_entries.insert(path, entry.preload);
        }
    }
    Ok(inline_entries)
}
