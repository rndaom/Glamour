//! Windows virtual VPK mount lifecycle: zero-driver loopback WebDAV (`mrxdav.sys`)
//! with automatic zero-privilege direct-file fallback and RAII teardown.
//!
//! Primary path on Windows:
//! 1. Spawns `webdav::spawn_loopback_webdav` on an ephemeral `127.0.0.1:<port>`.
//! 2. Probes `\\127.0.0.1@<port>\DavWWWRoot\synclock\pak01_dir.vpk` with a bounded timeout
//!    to verify the built-in Windows `WebClient` (`mrxdav.sys`) service is available.
//! 3. Links `<citadel_dir>/synclock` to `\\127.0.0.1@<port>\DavWWWRoot\synclock` via a
//!    directory symlink (`std::os::windows::fs::symlink_dir`).
//!
//! Automatic zero-privilege fallback (`DirectMaterialized`):
//! - If `WebClient` is disabled/unavailable, or creating the directory symlink fails due to
//!   missing privilege (Windows without Developer Mode or Administrator), or `<citadel_dir>/synclock`
//!   already contains unrelated user files, the loopback WebDAV server is stopped and a compact,
//!   self-contained `pak01_dir.vpk` (all inline `0x7FFF`) is materialized directly into
//!   `<citadel_dir>/synclock/pak01_dir.vpk`.
//! - Only static inline files (Panorama UI, patched soundstack, and multi-gen soundevents for
//!   heroes with active audio overrides) plus active modded hero assets are packed, keeping disk
//!   footprint compact (~1-35 MiB instead of ~1 GiB of sparse/zero chunks) while letting unmodded
//!   heroes fall through cleanly to stock `citadel/pak01_dir.vpk`.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(windows)]
use std::time::Duration;

use synclock_vrf::vpk::{
    VPK_INLINE_ARCHIVE, VPK_SIGNATURE, VPK_TERMINATOR, VpkDirSpec, build_vpk_v2_dir, crc32,
    normalize_path,
};
use synclock_vrf::vrf::VrfResource;

use crate::layout::{VirtualSlot, VirtualVpkBank};
use crate::webdav::{LoopbackWebDavHandle, spawn_loopback_webdav};
use crate::{Error, Result};

/// Active mount strategy selected by `WindowsMountSession::mount`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsMountMode {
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

/// RAII Windows virtual VPK mount handle (`<citadel_dir>/synclock`).
///
/// Dropping this session cleanly removes the WebDAV symlink + stops the loopback server
/// (in `LoopbackWebDav` mode), or removes only Synclock-generated `pak01_*.vpk` files
/// (in `DirectMaterialized` mode, never deleting unrelated user files).
pub struct WindowsMountSession {
    mountpoint: PathBuf,
    mode: WindowsMountMode,
    bank: Arc<VirtualVpkBank>,
    dav: Option<LoopbackWebDavHandle>,
    fallback_reason: Option<String>,
    materialized_files: Vec<PathBuf>,
    torn_down: bool,
}

impl WindowsMountSession {
    /// Mounts `<citadel_dir>/synclock` using loopback WebDAV when available on Windows,
    /// automatically falling back to `DirectMaterialized` when `WebClient` or directory
    /// symlinks are unavailable.
    pub fn mount(bank: Arc<VirtualVpkBank>, citadel_dir: impl AsRef<Path>) -> Result<Self> {
        #[cfg(windows)]
        {
            Self::mount_with_connector(bank, citadel_dir.as_ref(), windows_connect_webdav_symlink)
        }
        #[cfg(not(windows))]
        {
            Self::mount_with_connector(bank, citadel_dir.as_ref(), |_, _, _| {
                Err("Windows WebClient (mrxdav.sys) is only available on Windows".into())
            })
        }
    }

    /// Directly materializes `<citadel_dir>/synclock/pak01_dir.vpk` without attempting WebDAV.
    pub fn mount_direct_fallback(
        bank: Arc<VirtualVpkBank>,
        citadel_dir: impl AsRef<Path>,
    ) -> Result<Self> {
        let mountpoint = citadel_dir.as_ref().join("synclock");
        let _ = prepare_mountpoint_for_mount(&mountpoint)?;
        let report = materialize_compact_fallback(&bank, &mountpoint)?;
        Ok(Self {
            mountpoint,
            mode: WindowsMountMode::DirectMaterialized,
            bank,
            dav: None,
            fallback_reason: Some("direct-file fallback requested".into()),
            materialized_files: vec![report.dir_vpk_path],
            torn_down: false,
        })
    }

    /// Internal platform-agnostic mount orchestrator allowing deterministic unit tests of both
    /// `LoopbackWebDav` success and automatic fallback on any OS.
    pub(crate) fn mount_with_connector<F>(
        bank: Arc<VirtualVpkBank>,
        citadel_dir: &Path,
        connector: F,
    ) -> Result<Self>
    where
        F: FnOnce(&Path, &str, u64) -> std::result::Result<(), String>,
    {
        let mountpoint = citadel_dir.join("synclock");
        let prep = prepare_mountpoint_for_mount(&mountpoint)?;

        if prep == PrepareOutcome::ExistingUserFiles {
            let report = materialize_compact_fallback(&bank, &mountpoint)?;
            return Ok(Self {
                mountpoint,
                mode: WindowsMountMode::DirectMaterialized,
                bank,
                dav: None,
                fallback_reason: Some(
                    "mountpoint contains existing non-synclock files; using direct-file fallback"
                        .into(),
                ),
                materialized_files: vec![report.dir_vpk_path],
                torn_down: false,
            });
        }

        let dav = spawn_loopback_webdav(Arc::clone(&bank), 0)?;
        let port = dav.addr.port();
        let unc_target = dav.unc_synclock_dir();
        let expected_dir_len = bank.dir_vpk_bytes.len() as u64;

        match connector(&mountpoint, &unc_target, expected_dir_len) {
            Ok(()) => Ok(Self {
                mountpoint,
                mode: WindowsMountMode::LoopbackWebDav { port, unc_target },
                bank,
                dav: Some(dav),
                fallback_reason: None,
                materialized_files: Vec::new(),
                torn_down: false,
            }),
            Err(reason) => {
                dav.stop();
                let report = materialize_compact_fallback(&bank, &mountpoint)?;
                Ok(Self {
                    mountpoint,
                    mode: WindowsMountMode::DirectMaterialized,
                    bank,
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
    /// Returns `Ok(None)` in `LoopbackWebDav` mode (which already hot-swaps live).
    pub fn refresh_materialized(&mut self) -> Result<Option<MaterializedReport>> {
        if self.mode != WindowsMountMode::DirectMaterialized {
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
                let _ = std::fs::remove_file(self.mountpoint.join("pak01_dir.vpk.tmp"));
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
/// - Includes multi-gen `soundevents/hero/*.vsndevts_c` ONLY for heroes with active audio
///   overrides materialized, letting unmodded heroes fall through cleanly to stock Deadlock VPKs.
pub fn materialize_compact_fallback(
    bank: &VirtualVpkBank,
    target_dir: impl AsRef<Path>,
) -> Result<MaterializedReport> {
    let target_dir = target_dir.as_ref();
    let inline_static = extract_inline_entries_from_vpk_bytes(&bank.dir_vpk_bytes)?;
    let active_status = bank.active_status();

    let mut active_mod_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut heroes_with_active_audio: HashSet<String> = HashSet::new();
    let mut active_heroes = 0usize;

    for (chunk_idx, chunk) in bank.chunks.iter().enumerate() {
        let files_count = active_status.get(chunk_idx).map(|s| s.3).unwrap_or(0);
        if files_count == 0 {
            continue;
        }
        active_heroes += 1;

        let mut visual_slot_hits = 0usize;
        let mut root_model_modded = false;
        let mut root_audio_modded = false;
        let mut candidate_root_model: Option<(String, Vec<u8>)> = None;

        // 1. Slotted materials & textures (`models/synclock/...`) are never in `vanilla_stock_paths`,
        //    so probing them is pure in-memory lookup with zero stock disk I/O.
        for slot in &chunk.slots {
            if !slot.path.starts_with("models/synclock/") {
                continue;
            }
            if let Some(bytes) = read_exact_slot_bytes(bank, chunk_idx, slot) {
                active_mod_files.insert(slot.path.clone(), bytes);
                visual_slot_hits += 1;
            }
        }

        // 2. Root hero slots (root `.vmdl_c`, or chunk-backed `.vsndevts_c`).
        for slot in &chunk.slots {
            if slot.path.starts_with("models/synclock/")
                || slot.path.starts_with("sounds/synclock/")
            {
                continue;
            }
            let Some(bytes) = read_exact_slot_bytes(bank, chunk_idx, slot) else {
                continue;
            };
            if slot.path.ends_with(".vmdl_c") {
                if visual_slot_hits > 0 || vrf_references_synclock(&bytes) {
                    active_mod_files.insert(slot.path.clone(), bytes);
                    root_model_modded = true;
                } else {
                    candidate_root_model = Some((slot.path.clone(), bytes));
                }
            } else if vrf_references_synclock(&bytes) {
                active_mod_files.insert(slot.path.clone(), bytes);
                root_audio_modded = true;
            }
        }

        // 3. Audio slots (`sounds/synclock/...`) only when this hero has active files beyond visuals.
        let accounted_visual = visual_slot_hits + usize::from(root_model_modded);
        let maybe_has_audio = root_audio_modded || files_count > accounted_visual;
        if maybe_has_audio {
            let mut found_any_sound = false;
            for slot in &chunk.slots {
                if !slot.path.starts_with("sounds/synclock/") {
                    continue;
                }
                if let Some(bytes) = read_exact_slot_bytes(bank, chunk_idx, slot) {
                    active_mod_files.insert(slot.path.clone(), bytes);
                    found_any_sound = true;
                }
            }
            if found_any_sound || root_audio_modded {
                heroes_with_active_audio.insert(chunk.slug.clone());
            }
            // Also include any mesh-only `.vmdl_c` override whose RERL didn't reference `synclock`.
            if let Some((path, bytes)) = candidate_root_model {
                active_mod_files.insert(path, bytes);
            }
        }
    }

    let mut final_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut static_entries = 0usize;

    for (path, bytes) in inline_static {
        if path.ends_with(".vsndevts_c")
            && let Some(slug) = extract_synclock_sound_slug(&bytes)
            && !heroes_with_active_audio.contains(&slug)
        {
            continue;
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
    let tmp_path = target_dir.join("pak01_dir.vpk.tmp");
    if let Err(e) = std::fs::write(&tmp_path, &vpk_bytes) {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrepareOutcome {
    Clean,
    ExistingUserFiles,
}

fn prepare_mountpoint_for_mount(mountpoint: &Path) -> Result<PrepareOutcome> {
    let meta = match std::fs::symlink_metadata(mountpoint) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(PrepareOutcome::Clean),
        Err(e) => return Err(e.into()),
    };

    if meta.file_type().is_symlink() {
        remove_dir_symlink(mountpoint)?;
        return Ok(PrepareOutcome::Clean);
    }

    if !meta.is_dir() {
        return Err(Error::Layout(format!(
            "mountpoint '{}' already exists and is not a directory or symlink",
            mountpoint.display()
        )));
    }

    // Clean only Synclock-generated `pak01_*.vpk` leftovers from a prior crashed session.
    for entry in std::fs::read_dir(mountpoint)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if is_synclock_generated_vpk_name(name_str)
            && entry.file_type().is_ok_and(|ft| ft.is_file())
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }

    // Remove the directory only if it is now empty so `symlink_dir` can replace it cleanly.
    match std::fs::remove_dir(mountpoint) {
        Ok(()) => Ok(PrepareOutcome::Clean),
        Err(_) => Ok(PrepareOutcome::ExistingUserFiles),
    }
}

/// Cleans any leftover Synclock virtual mount symlink or Synclock-generated `pak01_*.vpk`
/// files under `<citadel_dir>/synclock`, preserving any unrelated user files.
pub fn cleanup_synclock_mountpoint(citadel_dir: &Path) -> Result<()> {
    let mountpoint = citadel_dir.join("synclock");
    let _ = prepare_mountpoint_for_mount(&mountpoint)?;
    Ok(())
}

fn is_synclock_generated_vpk_name(name: &str) -> bool {
    if name.eq_ignore_ascii_case("pak01_dir.vpk")
        || name.eq_ignore_ascii_case("pak01_dir.vpk.tmp")
    {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    let core = lower.strip_suffix(".tmp").unwrap_or(&lower);
    if let Some(digits) = core
        .strip_prefix("pak01_")
        .and_then(|s| s.strip_suffix(".vpk"))
    {
        return digits.len() == 3 && digits.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

fn remove_dir_symlink(path: &Path) -> std::io::Result<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if !meta.file_type().is_symlink() {
        return Ok(());
    }
    #[cfg(windows)]
    {
        std::fs::remove_dir(path)
    }
    #[cfg(not(windows))]
    {
        std::fs::remove_file(path)
    }
}

#[cfg(windows)]
fn windows_connect_webdav_symlink(
    mountpoint: &Path,
    unc_target: &str,
    expected_dir_vpk_len: u64,
) -> std::result::Result<(), String> {
    probe_unc_file_with_timeout(
        Path::new(unc_target).join("pak01_dir.vpk"),
        expected_dir_vpk_len,
        Duration::from_millis(2500),
    )?;

    std::os::windows::fs::symlink_dir(unc_target, mountpoint).map_err(|e| {
        format!(
            "symlink_dir({} -> {unc_target}) failed: {e} (enable Windows Developer Mode or run elevated for WebDAV hot-swap)",
            mountpoint.display()
        )
    })?;

    if let Err(reason) = probe_unc_file_with_timeout(
        mountpoint.join("pak01_dir.vpk"),
        expected_dir_vpk_len,
        Duration::from_millis(2500),
    ) {
        let _ = remove_dir_symlink(mountpoint);
        return Err(format!("symlink verification failed: {reason}"));
    }

    Ok(())
}

#[cfg(windows)]
fn probe_unc_file_with_timeout(
    path: PathBuf,
    expected_len: u64,
    timeout: Duration,
) -> std::result::Result<(), String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let probe_path = path.clone();
    std::thread::spawn(move || {
        let res = std::fs::metadata(&probe_path)
            .map_err(|e| format!("metadata({}) failed: {e}", probe_path.display()))
            .and_then(|meta| {
                if !meta.is_file() {
                    return Err(format!("{} is not a regular file", probe_path.display()));
                }
                if meta.len() != expected_len {
                    return Err(format!(
                        "{} size mismatch: got {}, expected {expected_len}",
                        probe_path.display(),
                        meta.len()
                    ));
                }
                Ok(())
            });
        let _ = tx.send(res);
    });
    match rx.recv_timeout(timeout) {
        Ok(res) => res,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(format!(
            "WebClient UNC probe timed out after {}ms for {} (is Windows WebClient service enabled?)",
            timeout.as_millis(),
            path.display()
        )),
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
    let chunk = &bank.chunks[chunk_idx];
    let _ = bank.read_chunk(chunk_idx, slot.offset, 1);
    let payload_len = bank
        .recent_reads(256)
        .into_iter()
        .rev()
        .find(|e| {
            e.hero_slug == chunk.slug && e.slot_path == slot.path && e.slot_rel_offset == 0
        })
        .map(|e| e.payload_len)
        .unwrap_or(0);
    if payload_len == 0 {
        return None;
    }
    let exact_len = payload_len.min(slot.length as usize);
    Some(bank.read_chunk(chunk_idx, slot.offset, exact_len))
}

fn vrf_references_synclock(bytes: &[u8]) -> bool {
    let Ok(vrf) = VrfResource::parse(bytes) else {
        return false;
    };
    if let Ok(rerl) = vrf.rerl_entries()
        && rerl
            .iter()
            .any(|e| e.path.to_ascii_lowercase().contains("synclock"))
    {
        return true;
    }
    if let Ok(strings) = vrf.kv3_strings_in(b"DATA")
        && strings
            .iter()
            .any(|s| s.to_ascii_lowercase().contains("synclock"))
    {
        return true;
    }
    false
}

fn extract_synclock_sound_slug(bytes: &[u8]) -> Option<String> {
    let vrf = VrfResource::parse(bytes).ok()?;
    let strings = vrf.kv3_strings_in(b"DATA").ok()?;
    for s in strings {
        let norm = normalize_path(&s);
        if let Some(rest) = norm.strip_prefix("sounds/synclock/")
            && let Some((slug, _)) = rest.split_once('/')
            && !slug.is_empty()
        {
            return Some(slug.to_string());
        }
    }
    None
}

/// Parses an in-memory VPK v1/v2 `_dir.vpk` binary and returns every inline (`0x7FFF`) entry.
fn extract_inline_entries_from_vpk_bytes(raw: &[u8]) -> Result<BTreeMap<String, Vec<u8>>> {
    if raw.len() < 12 {
        return Err(Error::Layout("dir VPK shorter than 12-byte header".into()));
    }
    let sig = u32::from_le_bytes(raw[0..4].try_into().unwrap());
    if sig != VPK_SIGNATURE {
        return Err(Error::Layout(format!(
            "bad dir VPK signature 0x{sig:08x}, expected 0x{VPK_SIGNATURE:08x}"
        )));
    }
    let version = u32::from_le_bytes(raw[4..8].try_into().unwrap());
    let tree_size = u32::from_le_bytes(raw[8..12].try_into().unwrap()) as usize;
    let hdr_size = match version {
        1 => 12usize,
        2 => 28usize,
        v => {
            return Err(Error::Layout(format!("unsupported dir VPK version {v}")));
        }
    };
    let tree_end = hdr_size
        .checked_add(tree_size)
        .ok_or_else(|| Error::Layout("dir VPK tree_size overflow".into()))?;
    if raw.len() < tree_end {
        return Err(Error::Layout("dir VPK truncated directory tree".into()));
    }

    let tree = &raw[hdr_size..tree_end];
    let mut cursor = 0usize;
    let mut inline_entries = BTreeMap::new();

    loop {
        let ext = read_cstr(tree, &mut cursor)?;
        if ext.is_empty() {
            break;
        }
        loop {
            let dir = read_cstr(tree, &mut cursor)?;
            if dir.is_empty() {
                break;
            }
            loop {
                let name = read_cstr(tree, &mut cursor)?;
                if name.is_empty() {
                    break;
                }
                if cursor + 18 > tree.len() {
                    return Err(Error::Layout("dir VPK truncated entry".into()));
                }
                let preload_len =
                    u16::from_le_bytes(tree[cursor + 4..cursor + 6].try_into().unwrap()) as usize;
                let archive_index =
                    u16::from_le_bytes(tree[cursor + 6..cursor + 8].try_into().unwrap());
                let entry_offset =
                    u32::from_le_bytes(tree[cursor + 8..cursor + 12].try_into().unwrap()) as usize;
                let entry_length =
                    u32::from_le_bytes(tree[cursor + 12..cursor + 16].try_into().unwrap()) as usize;
                let term =
                    u16::from_le_bytes(tree[cursor + 16..cursor + 18].try_into().unwrap());
                cursor += 18;
                if term != VPK_TERMINATOR {
                    return Err(Error::Layout(format!(
                        "dir VPK bad entry terminator 0x{term:04x}"
                    )));
                }
                if cursor + preload_len > tree.len() {
                    return Err(Error::Layout("dir VPK truncated preload bytes".into()));
                }
                let preload = &tree[cursor..cursor + preload_len];
                cursor += preload_len;

                if archive_index == VPK_INLINE_ARCHIVE {
                    let data_start = tree_end
                        .checked_add(entry_offset)
                        .ok_or_else(|| Error::Layout("inline entry offset overflow".into()))?;
                    let data_end = data_start
                        .checked_add(entry_length)
                        .ok_or_else(|| Error::Layout("inline entry length overflow".into()))?;
                    if data_end > raw.len() {
                        return Err(Error::Layout("inline entry extends past dir VPK EOF".into()));
                    }
                    let mut bytes = Vec::with_capacity(preload_len + entry_length);
                    bytes.extend_from_slice(preload);
                    bytes.extend_from_slice(&raw[data_start..data_end]);
                    inline_entries.insert(format_vpk_path(&dir, &name, &ext), bytes);
                }
            }
        }
    }

    Ok(inline_entries)
}

fn read_cstr(buf: &[u8], cursor: &mut usize) -> Result<String> {
    let start = *cursor;
    while *cursor < buf.len() && buf[*cursor] != 0 {
        *cursor += 1;
    }
    if *cursor >= buf.len() {
        return Err(Error::Layout("unterminated string in dir VPK tree".into()));
    }
    let s = String::from_utf8_lossy(&buf[start..*cursor]).into_owned();
    *cursor += 1;
    Ok(s)
}

fn format_vpk_path(dir: &str, name: &str, ext: &str) -> String {
    let mut s = String::new();
    if dir != " " && !dir.is_empty() {
        s.push_str(dir);
        s.push('/');
    }
    s.push_str(name);
    if ext != " " && !ext.is_empty() {
        s.push('.');
        s.push_str(ext);
    }
    normalize_path(&s)
}
