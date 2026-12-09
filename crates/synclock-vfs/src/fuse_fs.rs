//! Linux user-space FUSE3 virtual filesystem (`FOPEN_DIRECT_IO`) for `game/citadel/synclock/`.
//!
//! Setting `FOPEN_DIRECT_IO` in `open()` bypasses the Linux kernel page cache completely,
//! guaranteeing that even when Deadlock/Proton keeps `pak01_XXX.vpk` open across matches
//! with `FILE_SHARE_READ`, every `FioReadAt` immediately receives the latest swapped hero bytes.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use fuser::consts::FOPEN_DIRECT_IO;
use fuser::{
    BackgroundSession, FileAttr, FileType, Filesystem, MountOption, ReplyAttr, ReplyData,
    ReplyDirectory, ReplyEntry, ReplyOpen, ReplyStatfs, Request,
};

use crate::layout::VirtualVpkBank;
use crate::{Error, Result};

const TTL_ZERO: Duration = Duration::ZERO;
pub(crate) const ROOT_INO: u64 = 1;
pub(crate) const DIR_VPK_INO: u64 = 2;
pub(crate) const FIRST_CHUNK_INO: u64 = 3;
const MAX_SYNC_READ_WORKERS: usize = 32;

pub struct SynclockFuseFs {
    bank: Arc<VirtualVpkBank>,
    uid: u32,
    gid: u32,
    sync_workers: Arc<AtomicUsize>,
}

impl SynclockFuseFs {
    pub fn new(bank: Arc<VirtualVpkBank>) -> Self {
        // SAFETY: POSIX getuid/getgid are always safe to call.
        let uid = unsafe { libc::getuid() };
        let gid = unsafe { libc::getgid() };
        Self {
            bank,
            uid,
            gid,
            sync_workers: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn spawn_mount(
        bank: Arc<VirtualVpkBank>,
        mountpoint: impl AsRef<Path>,
    ) -> Result<BackgroundSession> {
        let mountpoint = mountpoint.as_ref();
        prepare_fuse_mountpoint(mountpoint)?;
        std::fs::create_dir_all(mountpoint)?;
        let fs = Self::new(bank);
        let options = vec![
            MountOption::RO,
            MountOption::FSName("synclock".into()),
            MountOption::DefaultPermissions,
        ];
        let session = fuser::spawn_mount2(fs, mountpoint, &options)?;
        Ok(session)
    }

    fn dir_attr(&self) -> FileAttr {
        FileAttr {
            ino: ROOT_INO,
            size: 0,
            blocks: 0,
            atime: UNIX_EPOCH,
            mtime: UNIX_EPOCH,
            ctime: UNIX_EPOCH,
            crtime: UNIX_EPOCH,
            kind: FileType::Directory,
            perm: 0o555,
            nlink: 2,
            uid: self.uid,
            gid: self.gid,
            rdev: 0,
            blksize: 4096,
            flags: 0,
        }
    }

    fn file_attr(&self, ino: u64, size: u64) -> FileAttr {
        FileAttr {
            ino,
            size,
            blocks: size.div_ceil(512),
            atime: UNIX_EPOCH,
            mtime: UNIX_EPOCH,
            ctime: UNIX_EPOCH,
            crtime: UNIX_EPOCH,
            kind: FileType::RegularFile,
            perm: 0o444,
            nlink: 1,
            uid: self.uid,
            gid: self.gid,
            rdev: 0,
            blksize: 4096,
            flags: 0,
        }
    }

    pub(crate) fn attr_for_ino(&self, ino: u64) -> Option<FileAttr> {
        if ino == ROOT_INO {
            return Some(self.dir_attr());
        }
        if ino == DIR_VPK_INO {
            return Some(self.file_attr(DIR_VPK_INO, self.bank.dir_vpk_bytes.len() as u64));
        }
        let chunk_idx = usize::try_from(ino.checked_sub(FIRST_CHUNK_INO)?).ok()?;
        self.bank
            .chunks
            .get(chunk_idx)
            .map(|c| self.file_attr(ino, c.total_size))
    }

    pub(crate) fn check_open_ino(&self, ino: u64) -> std::result::Result<(), libc::c_int> {
        if ino == ROOT_INO {
            return Err(libc::EISDIR);
        }
        if self.attr_for_ino(ino).is_some() {
            Ok(())
        } else {
            Err(libc::ENOENT)
        }
    }

    pub(crate) fn check_readdir_args(
        &self,
        ino: u64,
        offset: i64,
    ) -> std::result::Result<usize, libc::c_int> {
        if ino != ROOT_INO {
            return Err(libc::ENOTDIR);
        }
        if offset < 0 {
            return Err(libc::EINVAL);
        }
        Ok(usize::try_from(offset).unwrap_or(usize::MAX))
    }

    pub(crate) fn dir_vpk_read_slice(&self, off: u64, len: usize) -> &[u8] {
        let bytes = &self.bank.dir_vpk_bytes;
        let Ok(start) = usize::try_from(off) else {
            return &[];
        };
        if start >= bytes.len() {
            &[]
        } else {
            let end = start.saturating_add(len).min(bytes.len());
            &bytes[start..end]
        }
    }
}

fn prepare_fuse_mountpoint(mountpoint: &Path) -> Result<()> {
    match std::fs::symlink_metadata(mountpoint) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOTCONN | libc::EIO)) => {
            // Stale/defunct FUSE mount left behind by an abrupt crash.
            unmount_stale_fuse(mountpoint);
            Ok(())
        }
        Err(_) => {
            if is_fuse_mount_in_mountinfo(mountpoint) {
                unmount_stale_fuse(mountpoint);
            }
            Ok(())
        }
        Ok(_) => {
            // Mountpoint responded cleanly to stat. Avoid yanking an actively mounted
            // FUSE filesystem out from under another live Synclock instance.
            if is_fuse_mount_in_mountinfo(mountpoint) {
                return Err(Error::Layout(format!(
                    "mountpoint '{}' is already actively mounted by a live FUSE filesystem",
                    mountpoint.display()
                )));
            }
            Ok(())
        }
    }
}

fn unmount_stale_fuse(mountpoint: &Path) {
    let f3 = std::process::Command::new("fusermount3")
        .arg("-uz")
        .arg(mountpoint)
        .output();
    let ok = f3.as_ref().is_ok_and(|o| o.status.success());
    if !ok {
        let _ = std::process::Command::new("fusermount")
            .arg("-uz")
            .arg(mountpoint)
            .output();
    }
}

fn is_fuse_mount_in_mountinfo(mountpoint: &Path) -> bool {
    let Ok(mountinfo) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return false;
    };
    let target = resolve_mount_target_path(mountpoint);
    for line in mountinfo.lines() {
        let Some((before, after)) = line.split_once(" - ") else {
            continue;
        };
        let Some(raw_mp) = before.split_whitespace().nth(4) else {
            continue;
        };
        let Some(fstype) = after.split_whitespace().next() else {
            continue;
        };
        if !fstype.starts_with("fuse") {
            continue;
        }
        let unescaped = unescape_mountinfo_path(raw_mp);
        if Path::new(&unescaped) == target.as_path() {
            return true;
        }
    }
    false
}

fn resolve_mount_target_path(mountpoint: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(mountpoint) {
        return canon;
    }
    if mountpoint.is_absolute() {
        mountpoint.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(mountpoint)
    } else {
        mountpoint.to_path_buf()
    }
}

fn unescape_mountinfo_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && (b'0'..=b'3').contains(&bytes[i + 1])
            && (b'0'..=b'7').contains(&bytes[i + 2])
            && (b'0'..=b'7').contains(&bytes[i + 3])
        {
            let val = ((bytes[i + 1] - b'0') << 6)
                | ((bytes[i + 2] - b'0') << 3)
                | (bytes[i + 3] - b'0');
            out.push(val);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

struct SyncWorkerGuard(Arc<AtomicUsize>);

impl Drop for SyncWorkerGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Filesystem for SynclockFuseFs {
    fn lookup(&mut self, _req: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEntry) {
        if parent != ROOT_INO {
            reply.error(libc::ENOENT);
            return;
        }
        let Some(name_str) = name.to_str() else {
            reply.error(libc::ENOENT);
            return;
        };

        if name_str == "pak01_dir.vpk" {
            let attr = self.file_attr(DIR_VPK_INO, self.bank.dir_vpk_bytes.len() as u64);
            reply.entry(&TTL_ZERO, &attr, 0);
            return;
        }

        for (i, chunk) in self.bank.chunks.iter().enumerate() {
            if chunk.file_name == name_str {
                let ino = FIRST_CHUNK_INO + i as u64;
                let attr = self.file_attr(ino, chunk.total_size);
                reply.entry(&TTL_ZERO, &attr, 0);
                return;
            }
        }

        reply.error(libc::ENOENT);
    }

    fn getattr(&mut self, _req: &Request<'_>, ino: u64, _fh: Option<u64>, reply: ReplyAttr) {
        match self.attr_for_ino(ino) {
            Some(attr) => reply.attr(&TTL_ZERO, &attr),
            None => reply.error(libc::ENOENT),
        }
    }

    fn open(&mut self, _req: &Request<'_>, ino: u64, _flags: i32, reply: ReplyOpen) {
        match self.check_open_ino(ino) {
            Ok(()) => {
                // FOPEN_DIRECT_IO guarantees every read calls straight into our `read()` handler
                // without kernel page-cache staleness when hero skins flip between matches.
                reply.opened(0, FOPEN_DIRECT_IO);
            }
            Err(errno) => reply.error(errno),
        }
    }

    fn read(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        _fh: u64,
        offset: i64,
        size: u32,
        _flags: i32,
        _lock_owner: Option<u64>,
        reply: ReplyData,
    ) {
        if offset < 0 {
            reply.error(libc::EINVAL);
            return;
        }
        let off = offset as u64;
        let len = size as usize;

        if ino == DIR_VPK_INO {
            reply.data(self.dir_vpk_read_slice(off, len));
            return;
        }

        if let Some(raw_idx) = ino.checked_sub(FIRST_CHUNK_INO)
            && let Ok(chunk_idx) = usize::try_from(raw_idx)
            && chunk_idx < self.bank.chunks.len()
        {
            if self.bank.is_chunk_syncing(chunk_idx) {
                let prev = self.sync_workers.fetch_add(1, Ordering::AcqRel);
                if prev < MAX_SYNC_READ_WORKERS {
                    let bank = Arc::clone(&self.bank);
                    let workers = Arc::clone(&self.sync_workers);
                    let spawned = std::thread::Builder::new()
                        .name(format!("synclock-fuse-sync-{chunk_idx}"))
                        .spawn(move || {
                            let _guard = SyncWorkerGuard(workers);
                            let data = bank.read_chunk(chunk_idx, off, len);
                            reply.data(&data);
                        });
                    if spawned.is_err() {
                        // `reply` drops inside the failed closure, replying EIO cleanly.
                        self.sync_workers.fetch_sub(1, Ordering::AcqRel);
                    }
                    return;
                }
                self.sync_workers.fetch_sub(1, Ordering::AcqRel);
            }
            let data = self.bank.read_chunk(chunk_idx, off, len);
            reply.data(&data);
            return;
        }

        reply.error(libc::ENOENT);
    }

    fn readdir(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        _fh: u64,
        offset: i64,
        mut reply: ReplyDirectory,
    ) {
        let skip = match self.check_readdir_args(ino, offset) {
            Ok(s) => s,
            Err(errno) => {
                reply.error(errno);
                return;
            }
        };

        let mut entries: Vec<(u64, FileType, String)> =
            Vec::with_capacity(3 + self.bank.chunks.len());
        entries.push((ROOT_INO, FileType::Directory, ".".into()));
        entries.push((ROOT_INO, FileType::Directory, "..".into()));
        entries.push((DIR_VPK_INO, FileType::RegularFile, "pak01_dir.vpk".into()));
        for (i, chunk) in self.bank.chunks.iter().enumerate() {
            entries.push((
                FIRST_CHUNK_INO + i as u64,
                FileType::RegularFile,
                chunk.file_name.clone(),
            ));
        }

        for (idx, (entry_ino, kind, name)) in entries.into_iter().enumerate().skip(skip) {
            if reply.add(entry_ino, (idx + 1) as i64, kind, &name) {
                break;
            }
        }
        reply.ok();
    }

    fn statfs(&mut self, _req: &Request<'_>, _ino: u64, reply: ReplyStatfs) {
        const BLOCK_SIZE: u32 = 4096;
        let total_bytes: u64 = (self.bank.dir_vpk_bytes.len() as u64).saturating_add(
            self.bank
                .chunks
                .iter()
                .fold(0u64, |acc, c| acc.saturating_add(c.total_size)),
        );
        let blocks = total_bytes.div_ceil(BLOCK_SIZE as u64).max(1);
        let files = (self.bank.chunks.len() as u64).saturating_add(2);
        reply.statfs(blocks, 0, 0, files, 0, BLOCK_SIZE, 255, BLOCK_SIZE);
    }
}
