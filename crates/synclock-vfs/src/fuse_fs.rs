//! Linux user-space FUSE3 virtual filesystem (`FOPEN_DIRECT_IO`) for `game/citadel/synclock/`.
//!
//! Setting `FOPEN_DIRECT_IO` in `open()` bypasses the Linux kernel page cache completely,
//! guaranteeing that even when Deadlock/Proton keeps `pak01_XXX.vpk` open across matches
//! with `FILE_SHARE_READ`, every `FioReadAt` immediately receives the latest swapped hero bytes.

use std::ffi::OsStr;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use fuser::consts::FOPEN_DIRECT_IO;
use fuser::{
    BackgroundSession, FileAttr, FileType, Filesystem, MountOption, ReplyAttr, ReplyData,
    ReplyDirectory, ReplyEntry, ReplyOpen, Request,
};

use crate::layout::VirtualVpkBank;
use crate::Result;

const TTL_ZERO: Duration = Duration::ZERO;
const ROOT_INO: u64 = 1;
const DIR_VPK_INO: u64 = 2;
const FIRST_CHUNK_INO: u64 = 3;

pub struct SynclockFuseFs {
    bank: Arc<VirtualVpkBank>,
    uid: u32,
    gid: u32,
}

impl SynclockFuseFs {
    pub fn new(bank: Arc<VirtualVpkBank>) -> Self {
        // SAFETY: POSIX getuid/getgid are always safe to call.
        let uid = unsafe { libc::getuid() };
        let gid = unsafe { libc::getgid() };
        Self { bank, uid, gid }
    }

    pub fn spawn_mount(
        bank: Arc<VirtualVpkBank>,
        mountpoint: impl AsRef<Path>,
    ) -> Result<BackgroundSession> {
        let mountpoint = mountpoint.as_ref();
        // Clean up any stale FUSE mount left behind by an abrupt crash before mounting.
        let _ = std::process::Command::new("fusermount3")
            .arg("-uz")
            .arg(mountpoint)
            .output();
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

    fn attr_for_ino(&self, ino: u64) -> Option<FileAttr> {
        if ino == ROOT_INO {
            return Some(self.dir_attr());
        }
        if ino == DIR_VPK_INO {
            return Some(self.file_attr(DIR_VPK_INO, self.bank.dir_vpk_bytes.len() as u64));
        }
        let chunk_idx = (ino - FIRST_CHUNK_INO) as usize;
        self.bank
            .chunks
            .get(chunk_idx)
            .map(|c| self.file_attr(ino, c.total_size))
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
        if ino == DIR_VPK_INO || self.attr_for_ino(ino).is_some() {
            // FOPEN_DIRECT_IO guarantees every read calls straight into our `read()` handler
            // without kernel page-cache staleness when hero skins flip between matches.
            reply.opened(0, FOPEN_DIRECT_IO);
        } else {
            reply.error(libc::ENOENT);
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
            let bytes = &self.bank.dir_vpk_bytes;
            if off >= bytes.len() as u64 {
                reply.data(&[]);
            } else {
                let start = off as usize;
                let end = (start + len).min(bytes.len());
                reply.data(&bytes[start..end]);
            }
            return;
        }

        if ino >= FIRST_CHUNK_INO {
            let chunk_idx = (ino - FIRST_CHUNK_INO) as usize;
            if chunk_idx < self.bank.chunks.len() {
                let data = self.bank.read_chunk(chunk_idx, off, len);
                reply.data(&data);
                return;
            }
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
        if ino != ROOT_INO {
            reply.error(libc::ENOTDIR);
            return;
        }

        let mut entries: Vec<(u64, FileType, String)> = Vec::with_capacity(3 + self.bank.chunks.len());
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

        for (idx, (entry_ino, kind, name)) in entries.into_iter().enumerate().skip(offset as usize) {
            if reply.add(entry_ino, (idx + 1) as i64, kind, &name) {
                break;
            }
        }
        reply.ok();
    }
}
