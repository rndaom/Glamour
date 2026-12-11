//! Dynamic-loaded WinFsp v2.2 non-cached virtual filesystem backend for Windows.
//!
//! Zero external C SDK, zero `winfsp-sys`, zero build-time dependencies: discovers and
//! dynamically loads `winfsp-x64.dll` at runtime via Win32 FFI (`LoadLibraryW` / `GetProcAddress`),
//! exposing `<citadel_dir>/glamour/` as a read-only local disk volume (`WinFsp.Disk`).
//!
//! Setting `FspFsctlVolumeParams::file_info_timeout = 0` disables `FO_CACHE_SUPPORTED` inside
//! WinFsp's kernel FSD (`src/sys/create.c`), guaranteeing 100% non-cached direct I/O on every
//! `ReadFile` even when Deadlock holds `pak01_XXX.vpk` open with `FILE_SHARE_READ` across matches.

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::layout::VirtualVpkBank;

/// NTSTATUS return code type used throughout WinFsp callbacks and APIs.
pub type NtStatus = i32;

pub const STATUS_SUCCESS: NtStatus = 0x0000_0000u32 as i32;
pub const STATUS_BUFFER_OVERFLOW: NtStatus = 0x8000_0005u32 as i32;
pub const STATUS_INVALID_PARAMETER: NtStatus = 0xC000_000Du32 as i32;
pub const STATUS_END_OF_FILE: NtStatus = 0xC000_0011u32 as i32;
pub const STATUS_OBJECT_NAME_INVALID: NtStatus = 0xC000_0033u32 as i32;
pub const STATUS_OBJECT_NAME_NOT_FOUND: NtStatus = 0xC000_0034u32 as i32;
pub const STATUS_OBJECT_PATH_NOT_FOUND: NtStatus = 0xC000_003Au32 as i32;
pub const STATUS_MEDIA_WRITE_PROTECTED: NtStatus = 0xC000_00A2u32 as i32;
pub const STATUS_FILE_IS_A_DIRECTORY: NtStatus = 0xC000_00BAu32 as i32;
pub const STATUS_INTERNAL_ERROR: NtStatus = 0xC000_00E5u32 as i32;
pub const STATUS_NOT_A_DIRECTORY: NtStatus = 0xC000_0103u32 as i32;

pub const FILE_ATTRIBUTE_READONLY: u32 = 0x0000_0001;
pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;

pub const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
pub const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;

// Bitfield positions in `FSP_FSCTL_VOLUME_PARAMS` (`inc/winfsp/fsctl.h` lines 208-238).
pub const FSP_VOLUME_FLAG_CASE_SENSITIVE_SEARCH: u32 = 1 << 0;
pub const FSP_VOLUME_FLAG_CASE_PRESERVED_NAMES: u32 = 1 << 1;
pub const FSP_VOLUME_FLAG_UNICODE_ON_DISK: u32 = 1 << 2;
pub const FSP_VOLUME_FLAG_PERSISTENT_ACLS: u32 = 1 << 3;
pub const FSP_VOLUME_FLAG_READ_ONLY_VOLUME: u32 = 1 << 9;
pub const FSP_VOLUME_FLAG_POST_CLEANUP_WHEN_MODIFIED_ONLY: u32 = 1 << 10;
pub const FSP_VOLUME_FLAG_PASS_QUERY_DIRECTORY_PATTERN: u32 = 1 << 11;
pub const FSP_VOLUME_FLAG_FLUSH_AND_PURGE_ON_CLEANUP: u32 = 1 << 14;

const ROOT_NODE_ID: usize = 1;
const DIR_VPK_NODE_ID: usize = 2;
const FIRST_CHUNK_NODE_ID: usize = 3;

const SECTOR_SIZE: u64 = 4096;
const MIN_VOLUME_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
/// Fallback Windows FILETIME (2025-01-01 in 100ns ticks since 1601-01-01) so tools never see 0.
const DEFAULT_FILETIME: u64 = 133_800_000_000_000_000;
/// Difference between Windows FILETIME epoch (1601-01-01) and Unix epoch (1970-01-01) in 100ns ticks.
const WINDOWS_TO_UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;
const VOLUME_LABEL: &str = "Glamour";
const FILE_SYSTEM_NAME: &str = "GlamourVFS";
const VOLUME_SERIAL_NUMBER: u32 = 0x474C_4D52; // "GLMR"

/// WinFsp v2.2 `FSP_FSCTL_VOLUME_PARAMS` (`inc/winfsp/fsctl.h`, exact size = 504 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FspFsctlVolumeParams {
    pub version: u16,
    pub sector_size: u16,
    pub sectors_per_allocation_unit: u16,
    pub max_component_length: u16,
    pub volume_creation_time: u64,
    pub volume_serial_number: u32,
    pub transact_timeout: u32,
    pub irp_timeout: u32,
    pub irp_capacity: u32,
    pub file_info_timeout: u32,
    pub flags_v0: u32,
    pub prefix: [u16; 192],
    pub file_system_name: [u16; 16],
    pub flags_v1: u32,
    pub volume_info_timeout: u32,
    pub dir_info_timeout: u32,
    pub security_timeout: u32,
    pub stream_info_timeout: u32,
    pub ea_timeout: u32,
    pub fsext_control_code: u32,
    pub reserved32: [u32; 1],
    pub reserved64: [u64; 2],
}

/// WinFsp v2.2 `FSP_FSCTL_VOLUME_INFO` (`inc/winfsp/fsctl.h`, exact size = 88 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FspFsctlVolumeInfo {
    pub total_size: u64,
    pub free_size: u64,
    pub volume_label_length: u16,
    pub volume_label: [u16; 32],
}

/// WinFsp v2.2 `FSP_FSCTL_FILE_INFO` (`inc/winfsp/fsctl.h`, exact size = 72 bytes).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FspFsctlFileInfo {
    pub file_attributes: u32,
    pub reparse_tag: u32,
    pub allocation_size: u64,
    pub file_size: u64,
    pub creation_time: u64,
    pub last_access_time: u64,
    pub last_write_time: u64,
    pub change_time: u64,
    pub index_number: u64,
    pub hard_links: u32,
    pub ea_size: u32,
}

/// WinFsp v2.2 `FSP_FSCTL_DIR_INFO` header without trailing flexible `WCHAR FileNameBuf[]`
/// (`inc/winfsp/fsctl.h`, exact size = 104 bytes; `file_info` at byte offset 8).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FspFsctlDirInfoHeader {
    pub size: u16,
    pub _pad0: [u8; 6],
    pub file_info: FspFsctlFileInfo,
    pub padding: [u8; 24],
}

/// Leading header of WinFsp's `FSP_FILE_SYSTEM` (`inc/winfsp/winfsp.h`).
/// `user_context` sits at byte offset 8 on 64-bit targets.
#[repr(C)]
pub struct FspFileSystemHeader {
    pub version: u16,
    pub user_context: *mut c_void,
}

/// Callback signature for WinFsp's `CreateEx` operation.
pub type FspCreateExFn = unsafe extern "C" fn(
    *mut FspFileSystemHeader,
    *mut u16,
    u32,
    u32,
    u32,
    *mut c_void,
    u64,
    *mut c_void,
    u32,
    u8,
    *mut *mut c_void,
    *mut FspFsctlFileInfo,
) -> NtStatus;

/// WinFsp v2.2 `FSP_FILE_SYSTEM_INTERFACE` (`inc/winfsp/winfsp.h`, exact size = 64 pointers).
#[repr(C)]
pub struct FspFileSystemInterface {
    pub get_volume_info:
        Option<unsafe extern "C" fn(*mut FspFileSystemHeader, *mut FspFsctlVolumeInfo) -> NtStatus>,
    pub set_volume_label: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut u16,
            *mut FspFsctlVolumeInfo,
        ) -> NtStatus,
    >,
    pub get_security_by_name: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut u16,
            *mut u32,
            *mut c_void,
            *mut usize,
        ) -> NtStatus,
    >,
    pub create: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut u16,
            u32,
            u32,
            u32,
            *mut c_void,
            u64,
            *mut *mut c_void,
            *mut FspFsctlFileInfo,
        ) -> NtStatus,
    >,
    pub open: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut u16,
            u32,
            u32,
            *mut *mut c_void,
            *mut FspFsctlFileInfo,
        ) -> NtStatus,
    >,
    pub overwrite: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut c_void,
            u32,
            u8,
            u64,
            *mut FspFsctlFileInfo,
        ) -> NtStatus,
    >,
    pub cleanup:
        Option<unsafe extern "C" fn(*mut FspFileSystemHeader, *mut c_void, *mut u16, u32)>,
    pub close: Option<unsafe extern "C" fn(*mut FspFileSystemHeader, *mut c_void)>,
    pub read: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut c_void,
            *mut c_void,
            u64,
            u32,
            *mut u32,
        ) -> NtStatus,
    >,
    pub write: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut c_void,
            *mut c_void,
            u64,
            u32,
            u8,
            u8,
            *mut u32,
            *mut FspFsctlFileInfo,
        ) -> NtStatus,
    >,
    pub flush: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut c_void,
            *mut FspFsctlFileInfo,
        ) -> NtStatus,
    >,
    pub get_file_info: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut c_void,
            *mut FspFsctlFileInfo,
        ) -> NtStatus,
    >,
    pub set_basic_info: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut c_void,
            u32,
            u64,
            u64,
            u64,
            u64,
            *mut FspFsctlFileInfo,
        ) -> NtStatus,
    >,
    pub set_file_size: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut c_void,
            u64,
            u8,
            *mut FspFsctlFileInfo,
        ) -> NtStatus,
    >,
    pub can_delete: Option<
        unsafe extern "C" fn(*mut FspFileSystemHeader, *mut c_void, *mut u16) -> NtStatus,
    >,
    pub rename: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut c_void,
            *mut u16,
            *mut u16,
            u8,
        ) -> NtStatus,
    >,
    pub get_security: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut c_void,
            *mut c_void,
            *mut usize,
        ) -> NtStatus,
    >,
    pub set_security: Option<
        unsafe extern "C" fn(*mut FspFileSystemHeader, *mut c_void, u32, *mut c_void) -> NtStatus,
    >,
    pub read_directory: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut c_void,
            *mut u16,
            *mut u16,
            *mut c_void,
            u32,
            *mut u32,
        ) -> NtStatus,
    >,
    pub resolve_reparse_points: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut u16,
            u32,
            u8,
            *mut c_void,
            *mut c_void,
            *mut usize,
        ) -> NtStatus,
    >,
    pub get_reparse_point: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut c_void,
            *mut u16,
            *mut c_void,
            *mut usize,
        ) -> NtStatus,
    >,
    pub set_reparse_point: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut c_void,
            *mut u16,
            *mut c_void,
            usize,
        ) -> NtStatus,
    >,
    pub delete_reparse_point: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut c_void,
            *mut u16,
            *mut c_void,
            usize,
        ) -> NtStatus,
    >,
    pub get_stream_info: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut c_void,
            *mut c_void,
            u32,
            *mut u32,
        ) -> NtStatus,
    >,
    pub get_dir_info_by_name: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut c_void,
            *mut u16,
            *mut FspFsctlDirInfoHeader,
        ) -> NtStatus,
    >,
    pub control: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut c_void,
            u32,
            *mut c_void,
            u32,
            *mut c_void,
            u32,
            *mut u32,
        ) -> NtStatus,
    >,
    pub set_delete: Option<
        unsafe extern "C" fn(*mut FspFileSystemHeader, *mut c_void, *mut u16, u8) -> NtStatus,
    >,
    pub create_ex: Option<FspCreateExFn>,
    pub overwrite_ex: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut c_void,
            u32,
            u8,
            u64,
            *mut c_void,
            u32,
            *mut FspFsctlFileInfo,
        ) -> NtStatus,
    >,
    pub get_ea: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut c_void,
            *mut c_void,
            u32,
            *mut u32,
        ) -> NtStatus,
    >,
    pub set_ea: Option<
        unsafe extern "C" fn(
            *mut FspFileSystemHeader,
            *mut c_void,
            *mut c_void,
            u32,
            *mut FspFsctlFileInfo,
        ) -> NtStatus,
    >,
    pub obsolete0: Option<unsafe extern "C" fn() -> NtStatus>,
    pub dispatcher_stopped: Option<unsafe extern "C" fn(*mut FspFileSystemHeader, u8)>,
    pub reserved: [Option<unsafe extern "C" fn() -> NtStatus>; 31],
}

// Compile-time ABI layout verification against WinFsp v2.2 C headers (`fsctl.h` / `winfsp.h`).
const _: () = {
    assert!(std::mem::size_of::<FspFsctlVolumeParams>() == 504);
    assert!(std::mem::offset_of!(FspFsctlVolumeParams, file_info_timeout) == 32);
    assert!(std::mem::offset_of!(FspFsctlVolumeParams, flags_v0) == 36);
    assert!(std::mem::offset_of!(FspFsctlVolumeParams, prefix) == 40);
    assert!(std::mem::offset_of!(FspFsctlVolumeParams, file_system_name) == 424);
    assert!(std::mem::offset_of!(FspFsctlVolumeParams, flags_v1) == 456);

    assert!(std::mem::size_of::<FspFsctlVolumeInfo>() == 88);
    assert!(std::mem::size_of::<FspFsctlFileInfo>() == 72);
    assert!(std::mem::size_of::<FspFsctlDirInfoHeader>() == 104);
    assert!(std::mem::offset_of!(FspFsctlDirInfoHeader, file_info) == 8);
    assert!(std::mem::size_of::<FspFileSystemInterface>() == 64 * std::mem::size_of::<usize>());

    #[cfg(target_pointer_width = "64")]
    assert!(std::mem::offset_of!(FspFileSystemHeader, user_context) == 8);
};

/// Virtual node identifier encoded directly as a non-null WinFsp `FileContext` pointer token
/// (zero heap allocations per `Open` / `Close`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WinFspNode {
    Root,
    DirVpk,
    Chunk(usize),
}

impl WinFspNode {
    pub fn to_context_token(self) -> usize {
        match self {
            Self::Root => ROOT_NODE_ID,
            Self::DirVpk => DIR_VPK_NODE_ID,
            Self::Chunk(idx) => FIRST_CHUNK_NODE_ID + idx,
        }
    }

    pub fn from_context_token(token: usize, chunk_count: usize) -> Option<Self> {
        match token {
            ROOT_NODE_ID => Some(Self::Root),
            DIR_VPK_NODE_ID => Some(Self::DirVpk),
            n if n >= FIRST_CHUNK_NODE_ID => {
                let idx = n - FIRST_CHUNK_NODE_ID;
                if idx < chunk_count {
                    Some(Self::Chunk(idx))
                } else {
                    None
                }
            }
            _ => None,
        }
    }
}

/// Pre-sorted directory entry exposed under `<citadel_dir>/glamour/`.
#[derive(Debug, Clone)]
pub struct WinFspDirEntry {
    pub name: String,
    pub lower_name: String,
    pub utf16_name: Vec<u16>,
    pub node: WinFspNode,
}

/// Pure-Rust virtual filesystem state backing the WinFsp callbacks.
/// Immutable after creation except for live reads through `Arc<VirtualVpkBank>`.
pub struct WinFspFsState {
    bank: Arc<VirtualVpkBank>,
    entries: Vec<WinFspDirEntry>,
    entry_by_lower: HashMap<String, usize>,
    total_volume_bytes: u64,
    volume_creation_time: u64,
}

impl WinFspFsState {
    pub fn new(bank: Arc<VirtualVpkBank>) -> Self {
        let mut entries = Vec::with_capacity(1 + bank.chunks.len());
        let mut total_bytes = align_up_u64(bank.dir_vpk_bytes.len() as u64, SECTOR_SIZE);

        entries.push(WinFspDirEntry {
            name: "pak01_dir.vpk".into(),
            lower_name: "pak01_dir.vpk".into(),
            utf16_name: "pak01_dir.vpk".encode_utf16().collect(),
            node: WinFspNode::DirVpk,
        });

        for (idx, chunk) in bank.chunks.iter().enumerate() {
            total_bytes = total_bytes.saturating_add(align_up_u64(chunk.total_size, SECTOR_SIZE));
            entries.push(WinFspDirEntry {
                name: chunk.file_name.clone(),
                lower_name: chunk.file_name.to_ascii_lowercase(),
                utf16_name: chunk.file_name.encode_utf16().collect(),
                node: WinFspNode::Chunk(idx),
            });
        }

        entries.sort_by(|a, b| a.lower_name.cmp(&b.lower_name));
        let mut entry_by_lower = HashMap::with_capacity(entries.len());
        for (i, entry) in entries.iter().enumerate() {
            entry_by_lower.insert(entry.lower_name.clone(), i);
        }

        let volume_creation_time = unix_secs_to_filetime(bank.created_unix_secs());
        Self {
            bank,
            entries,
            entry_by_lower,
            total_volume_bytes: total_bytes.max(MIN_VOLUME_TOTAL_BYTES),
            volume_creation_time,
        }
    }

    pub fn bank(&self) -> &VirtualVpkBank {
        &self.bank
    }

    pub fn entries(&self) -> &[WinFspDirEntry] {
        &self.entries
    }

    /// Resolves a WinFsp NT path (e.g. `"\\"`, `"\\pak01_dir.vpk"`, `"\\PAK01_001.VPK"`)
    /// case-insensitively into a `WinFspNode` or exact NTSTATUS error code.
    pub fn resolve_path(&self, raw_path: &str) -> std::result::Result<WinFspNode, NtStatus> {
        let trimmed = raw_path.trim_start_matches('\\');
        if trimmed.is_empty() {
            return Ok(WinFspNode::Root);
        }

        if let Some((first, rest)) = trimmed.split_once('\\') {
            let first_lower = first.to_ascii_lowercase();
            if self.entry_by_lower.contains_key(&first_lower) {
                return Err(STATUS_NOT_A_DIRECTORY);
            }
            if rest.is_empty() {
                return Err(STATUS_OBJECT_NAME_NOT_FOUND);
            }
            return Err(STATUS_OBJECT_PATH_NOT_FOUND);
        }

        if trimmed.contains(':') {
            return Err(STATUS_OBJECT_NAME_NOT_FOUND);
        }

        let lower = trimmed.to_ascii_lowercase();
        if let Some(&idx) = self.entry_by_lower.get(&lower) {
            Ok(self.entries[idx].node)
        } else {
            Err(STATUS_OBJECT_NAME_NOT_FOUND)
        }
    }

    pub fn file_attributes(&self, node: WinFspNode) -> u32 {
        match node {
            WinFspNode::Root => FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_READONLY,
            WinFspNode::DirVpk | WinFspNode::Chunk(_) => FILE_ATTRIBUTE_READONLY,
        }
    }

    pub fn file_size(&self, node: WinFspNode) -> Option<u64> {
        match node {
            WinFspNode::Root => Some(0),
            WinFspNode::DirVpk => Some(self.bank.dir_vpk_bytes.len() as u64),
            WinFspNode::Chunk(idx) => self.bank.chunks.get(idx).map(|c| c.total_size),
        }
    }

    pub fn file_info(&self, node: WinFspNode) -> Option<FspFsctlFileInfo> {
        let size = self.file_size(node)?;
        let attrs = self.file_attributes(node);
        let alloc = match node {
            WinFspNode::Root => 0,
            WinFspNode::DirVpk | WinFspNode::Chunk(_) => align_up_u64(size, SECTOR_SIZE),
        };
        let modified = unix_secs_to_filetime(self.bank.last_modified_unix_secs());
        Some(FspFsctlFileInfo {
            file_attributes: attrs,
            reparse_tag: 0,
            allocation_size: alloc,
            file_size: size,
            creation_time: self.volume_creation_time,
            last_access_time: modified,
            last_write_time: modified,
            change_time: modified,
            index_number: node.to_context_token() as u64,
            hard_links: 0,
            ea_size: 0,
        })
    }

    pub fn volume_info(&self) -> FspFsctlVolumeInfo {
        let mut label_buf = [0u16; 32];
        let mut count = 0usize;
        for u in VOLUME_LABEL.encode_utf16().take(label_buf.len()) {
            label_buf[count] = u;
            count += 1;
        }
        FspFsctlVolumeInfo {
            total_size: self.total_volume_bytes,
            free_size: 0,
            volume_label_length: (count * 2) as u16,
            volume_label: label_buf,
        }
    }

    pub fn build_volume_params(&self) -> FspFsctlVolumeParams {
        let mut fs_name = [0u16; 16];
        for (slot, unit) in fs_name.iter_mut().zip(FILE_SYSTEM_NAME.encode_utf16()) {
            *slot = unit;
        }
        FspFsctlVolumeParams {
            version: std::mem::size_of::<FspFsctlVolumeParams>() as u16,
            sector_size: SECTOR_SIZE as u16,
            sectors_per_allocation_unit: 1,
            max_component_length: 255,
            volume_creation_time: self.volume_creation_time,
            volume_serial_number: VOLUME_SERIAL_NUMBER,
            transact_timeout: 0,
            irp_timeout: 0,
            irp_capacity: 0,
            // CRITICAL: FileInfoTimeout == 0 disables FO_CACHE_SUPPORTED in WinFsp's kernel FSD,
            // forcing 100% non-cached direct I/O on every ReadFile even on already-open handles.
            file_info_timeout: 0,
            flags_v0: FSP_VOLUME_FLAG_CASE_PRESERVED_NAMES
                | FSP_VOLUME_FLAG_UNICODE_ON_DISK
                | FSP_VOLUME_FLAG_READ_ONLY_VOLUME
                | FSP_VOLUME_FLAG_POST_CLEANUP_WHEN_MODIFIED_ONLY
                | FSP_VOLUME_FLAG_FLUSH_AND_PURGE_ON_CLEANUP,
            prefix: [0u16; 192],
            file_system_name: fs_name,
            flags_v1: 0,
            volume_info_timeout: 0,
            dir_info_timeout: 0,
            security_timeout: 0,
            stream_info_timeout: 0,
            ea_timeout: 0,
            fsext_control_code: 0,
            reserved32: [0; 1],
            reserved64: [0; 2],
        }
    }

    /// Returns all directory entries sorted strictly after `marker` (case-insensitive).
    pub fn entries_after_marker(&self, marker: Option<&str>) -> &[WinFspDirEntry] {
        let Some(marker_str) = marker else {
            return &self.entries;
        };
        let marker_lower = marker_str.to_ascii_lowercase();
        let start = self
            .entries
            .partition_point(|e| e.lower_name.as_str() <= marker_lower.as_str());
        &self.entries[start..]
    }

    /// Reads bytes from `node` at `offset` directly into `dst` (non-cached).
    /// Returns `Err(STATUS_END_OF_FILE)` when `offset >= file_size`.
    pub fn read_node(
        &self,
        node: WinFspNode,
        offset: u64,
        dst: &mut [u8],
    ) -> std::result::Result<usize, NtStatus> {
        match node {
            WinFspNode::Root => Err(STATUS_INVALID_PARAMETER),
            WinFspNode::DirVpk => {
                let bytes = &self.bank.dir_vpk_bytes;
                let total = bytes.len() as u64;
                if offset >= total {
                    return Err(STATUS_END_OF_FILE);
                }
                if dst.is_empty() {
                    return Ok(0);
                }
                let start = offset as usize;
                let n = (bytes.len() - start).min(dst.len());
                dst[..n].copy_from_slice(&bytes[start..start + n]);
                Ok(n)
            }
            WinFspNode::Chunk(chunk_idx) => {
                let Some(chunk) = self.bank.chunks.get(chunk_idx) else {
                    return Err(STATUS_INVALID_PARAMETER);
                };
                if offset >= chunk.total_size {
                    return Err(STATUS_END_OF_FILE);
                }
                if dst.is_empty() {
                    return Ok(0);
                }
                let n = self.bank.read_chunk_into(chunk_idx, offset, dst);
                if n == 0 {
                    return Err(STATUS_END_OF_FILE);
                }
                Ok(n)
            }
        }
    }
}

/// Validates `CreateOptions` directory/non-directory constraints for `Open`.
pub fn validate_open_options(
    node: WinFspNode,
    create_options: u32,
) -> std::result::Result<(), NtStatus> {
    if (create_options & FILE_DIRECTORY_FILE) != 0 && !matches!(node, WinFspNode::Root) {
        return Err(STATUS_NOT_A_DIRECTORY);
    }
    if (create_options & FILE_NON_DIRECTORY_FILE) != 0 && matches!(node, WinFspNode::Root) {
        return Err(STATUS_FILE_IS_A_DIRECTORY);
    }
    Ok(())
}

/// Normalizes a mountpoint path for WinFsp's `FspFileSystemSetMountPoint`:
/// converts `/` to `\`, strips any extended-length `\\?\` / `\\.\` prefix (mapping `\\?\UNC\`
/// back to `\\`), and trims trailing backslashes without corrupting drive roots (`C:\`).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn normalize_winfsp_mountpoint(path: &Path) -> String {
    let mut normalized = path.to_string_lossy().replace('/', "\\");
    if normalized.len() >= 8 && normalized.as_bytes()[..8].eq_ignore_ascii_case(br"\\?\UNC\") {
        normalized = format!(r"\\{}", &normalized[8..]);
    } else if let Some(rest) = normalized
        .strip_prefix(r"\\?\")
        .or_else(|| normalized.strip_prefix(r"\\.\"))
    {
        normalized = rest.to_string();
    }
    while normalized.ends_with('\\') {
        let is_drive_root = normalized.len() == 3
            && normalized.as_bytes()[1] == b':'
            && normalized.as_bytes()[2] == b'\\';
        if is_drive_root || normalized == r"\\" {
            break;
        }
        normalized.pop();
    }
    normalized
}

fn unix_secs_to_filetime(unix_secs: u64) -> u64 {
    if unix_secs == 0 {
        DEFAULT_FILETIME
    } else {
        WINDOWS_TO_UNIX_EPOCH_TICKS.saturating_add(unix_secs.saturating_mul(10_000_000))
    }
}

fn align_up_u64(n: u64, align: u64) -> u64 {
    if n == 0 {
        0
    } else {
        n.saturating_add(align - 1) & !(align - 1)
    }
}

/// Discovers the installed `winfsp-x64.dll` path following WinFsp's official `FspLoad` order:
/// 1. `HKLM\SOFTWARE\WOW6432Node\WinFsp\InstallDir` + `bin\winfsp-x64.dll`
/// 2. `HKLM\SOFTWARE\WinFsp\InstallDir` + `bin\winfsp-x64.dll`
/// 3. Standard fallback paths under `C:\Program Files (x86)\WinFsp\` and `C:\Program Files\WinFsp\`.
///
/// Returns `None` on non-Windows targets or when `winfsp-x64.dll` is not present on disk.
pub fn find_winfsp_dll_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        win32::find_winfsp_dll_path_windows()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Returns `true` if `winfsp-x64.dll` is installed and discoverable on this Windows host.
pub fn is_winfsp_installed() -> bool {
    find_winfsp_dll_path().is_some()
}

/// Runtime registration and health state of the Windows `WinFsp` kernel filesystem driver service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WinFspDriverState {
    /// `WinFsp` kernel driver service is currently loaded (`STATE : 4 RUNNING`).
    Running,
    /// `WinFsp` kernel driver service is registered as `DEMAND_START` or `AUTO_START` and ready
    /// to load on first mount (normal when no virtual volume is currently mounted).
    OnDemandReady,
    /// `WinFsp` kernel driver service is registered, but its `START_TYPE` is `DISABLED`.
    Disabled,
    /// `WinFsp` kernel driver service is not registered in the Windows Service Control Manager.
    NotRegistered,
    /// `WinFsp` kernel driver service is stopped with a non-trivial Win32 exit code (e.g. driver
    /// signature failure or pending reboot).
    LoadError(u32),
    /// Could not query Windows Service Control Manager (e.g. `sc.exe` unavailable or ambiguous output).
    Unknown,
}

impl WinFspDriverState {
    /// Returns `true` if the WinFsp kernel driver service is healthy and capable of mounting.
    pub fn is_usable(self) -> bool {
        matches!(self, Self::Running | Self::OnDemandReady)
    }
}

/// Parses `sc.exe query WinFsp` (and optional `sc.exe qc WinFsp`) stdout into [`WinFspDriverState`].
pub fn parse_winfsp_sc_output(
    query_exit_ok: bool,
    query_stdout: &str,
    qc_stdout: Option<&str>,
) -> WinFspDriverState {
    let q_upper = query_stdout.to_ascii_uppercase();
    if !query_exit_ok {
        if q_upper.contains("1060") || q_upper.contains("DOES NOT EXIST") {
            return WinFspDriverState::NotRegistered;
        }
        return WinFspDriverState::Unknown;
    }

    if let Some(qc) = qc_stdout {
        let qc_upper = qc.to_ascii_uppercase();
        if qc_upper.lines().any(|l| {
            let t = l.trim();
            t.starts_with("START_TYPE") && t.contains("DISABLED")
        }) {
            return WinFspDriverState::Disabled;
        }
    }

    let mut state_running = false;
    let mut state_stopped = false;
    let mut win32_exit_code: Option<u32> = None;

    for line in q_upper.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("STATE") {
            if trimmed.contains("RUNNING") || trimmed.contains(": 4 ") {
                state_running = true;
            } else if trimmed.contains("STOPPED") || trimmed.contains(": 1 ") {
                state_stopped = true;
            }
        } else if trimmed.starts_with("WIN32_EXIT_CODE")
            && let Some((_, rhs)) = trimmed.split_once(':')
            && let Some(first_tok) = rhs.split_whitespace().next()
            && let Ok(code) = first_tok.parse::<u32>()
        {
            win32_exit_code = Some(code);
        }
    }

    if state_running {
        return WinFspDriverState::Running;
    }
    if state_stopped {
        // 0 = clean stop; 1077 = ERROR_SERVICE_NEVER_STARTED (normal for DEMAND_START kernel drivers).
        if let Some(code) = win32_exit_code
            && code != 0
            && code != 1077
        {
            return WinFspDriverState::LoadError(code);
        }
        return WinFspDriverState::OnDemandReady;
    }

    WinFspDriverState::Unknown
}

/// Win32 `SERVICE_STATUS.dwCurrentState` / `QUERY_SERVICE_CONFIGW.dwStartType` classification
/// used by the locale-independent Win32 Service Control Manager query on Windows.
pub fn classify_winfsp_service_status(
    current_state: u32,
    win32_exit_code: u32,
    start_type: Option<u32>,
) -> WinFspDriverState {
    const SERVICE_STOPPED: u32 = 1;
    const SERVICE_START_PENDING: u32 = 2;
    const SERVICE_RUNNING: u32 = 4;
    const SERVICE_DISABLED: u32 = 4;
    const ERROR_SERVICE_NEVER_STARTED: u32 = 1077;

    if current_state == SERVICE_RUNNING || current_state == SERVICE_START_PENDING {
        return WinFspDriverState::Running;
    }
    if start_type == Some(SERVICE_DISABLED) {
        return WinFspDriverState::Disabled;
    }
    if current_state == SERVICE_STOPPED {
        if win32_exit_code != 0 && win32_exit_code != ERROR_SERVICE_NEVER_STARTED {
            return WinFspDriverState::LoadError(win32_exit_code);
        }
        return WinFspDriverState::OnDemandReady;
    }
    WinFspDriverState::Unknown
}

// Match WinFsp's FspSxsIdent lookup. The MSI's bin junction can point at a
// different instance after an upgrade, so a leftover service isn't sufficient.
#[cfg(any(windows, test))]
fn winfsp_service_name(dll: &Path) -> String {
    use std::io::Read;

    let mut buf = [0; 32];
    if let Ok(n) = std::fs::File::open(dll.with_file_name("winfsp.sxs"))
        .and_then(|mut file| file.read(&mut buf))
    {
        let id = buf[..n]
            .split(|b| matches!(b, b'\r' | b'\n'))
            .next()
            .unwrap_or_default();
        if let Ok(id) = std::str::from_utf8(id)
            && !id.is_empty()
            && !id.contains('\0')
        {
            return format!("WinFsp+{id}");
        }
    }

    let resolved = dll.canonicalize().unwrap_or_else(|_| dll.to_owned());
    for dir in resolved.ancestors().skip(1) {
        if let Some(parent) = dir.parent().and_then(Path::file_name)
            && parent.eq_ignore_ascii_case("SxS")
            && let Some(name) = dir.file_name().and_then(|n| n.to_str())
            && let Some((prefix, id)) = name.split_at_checked(4)
            && prefix.eq_ignore_ascii_case("sxs.")
            && !id.is_empty()
        {
            return format!("WinFsp+{id}");
        }
    }
    "WinFsp".into()
}

/// Queries the Windows `WinFsp` kernel driver service directly via the Win32 Service Control
/// Manager (`OpenSCManagerW` / `OpenServiceW` / `QueryServiceStatus` / `QueryServiceConfigW`,
/// locale-independent and requiring no UAC or child process).
pub fn query_winfsp_driver_state() -> WinFspDriverState {
    #[cfg(windows)]
    {
        win32::query_winfsp_driver_state_scm()
    }
    #[cfg(not(windows))]
    {
        WinFspDriverState::NotRegistered
    }
}

/// Live WinFsp mount handle with RAII teardown (`stop()` / `Drop`).
#[cfg(windows)]
pub struct WinFspMountHandle {
    bank: Arc<VirtualVpkBank>,
    module: *mut c_void,
    api: win32::WinFspApi,
    fs: *mut FspFileSystemHeader,
    ctx_ptr: *mut win32::WinFspContext,
    stopped: bool,
}

#[cfg(windows)]
// SAFETY: `WinFspMountHandle` exclusively owns `fs`, `ctx_ptr`, and `module`, and WinFsp's
// stop/remove/delete APIs and `FreeLibrary` are safe to invoke from any thread.
unsafe impl Send for WinFspMountHandle {}

#[cfg(windows)]
impl WinFspMountHandle {
    /// Dynamically loads `winfsp-x64.dll`, mounts `bank` at `mountpoint` as a read-only
    /// non-cached WinFsp disk volume, starts 16 dispatcher threads, and probes live reads.
    pub fn mount(
        bank: Arc<VirtualVpkBank>,
        mountpoint: &Path,
    ) -> std::result::Result<Self, String> {
        win32::mount_winfsp(bank, mountpoint)
    }

    /// Idempotently stops the WinFsp dispatcher, unmounts the directory junction, deletes the
    /// filesystem object, frees the context, and unloads `winfsp-x64.dll`.
    pub fn stop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        // Release any active HeroSyncGates first so dispatcher threads blocked in `read_chunk`
        // wake immediately before `FspFileSystemStopDispatcher` joins them.
        self.bank.clear_all_sync_gates();
        unsafe {
            (self.api.stop_dispatcher)(self.fs);
            (self.api.remove_mount_point)(self.fs);
            (self.api.delete)(self.fs);
            drop(Box::from_raw(self.ctx_ptr));
            win32::free_library(self.module);
        }
    }
}

#[cfg(windows)]
impl Drop for WinFspMountHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Non-Windows stub handle so `WindowsMountSession` compiles cleanly cross-platform.
#[cfg(not(windows))]
pub struct WinFspMountHandle {
    _private: (),
}

#[cfg(not(windows))]
impl WinFspMountHandle {
    #[allow(dead_code)]
    pub fn mount(
        _bank: Arc<VirtualVpkBank>,
        _mountpoint: &Path,
    ) -> std::result::Result<Self, String> {
        Err("WinFsp live mount driver is only available on Windows".into())
    }

    pub fn stop(&mut self) {}
}

#[cfg(windows)]
mod win32 {
    use std::ffi::{OsString, c_char, c_void};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::path::{Path, PathBuf};
    use std::ptr;
    use std::sync::Arc;

    use crate::layout::VirtualVpkBank;
    use crate::windows_mount::probe_dir_and_chunk_read;

    use super::{
        FspFileSystemHeader, FspFileSystemInterface, FspFsctlDirInfoHeader, FspFsctlFileInfo,
        FspFsctlVolumeInfo, FspFsctlVolumeParams, NtStatus, STATUS_BUFFER_OVERFLOW,
        STATUS_END_OF_FILE, STATUS_INTERNAL_ERROR, STATUS_INVALID_PARAMETER,
        STATUS_MEDIA_WRITE_PROTECTED, STATUS_NOT_A_DIRECTORY, STATUS_OBJECT_NAME_INVALID,
        STATUS_OBJECT_NAME_NOT_FOUND, STATUS_SUCCESS, WinFspFsState, WinFspMountHandle, WinFspNode,
        normalize_winfsp_mountpoint, validate_open_options,
    };

    // 32 dispatcher threads ensure even 12 simultaneous gated hero model reads on match load
    // leave 20 threads free to serve `pak01_dir.vpk`, metadata, and unblocked heroes.
    const DISPATCHER_THREAD_COUNT: u32 = 32;
    const RRF_RT_REG_SZ: u32 = 0x0000_0002;
    const ERROR_SUCCESS: i32 = 0;
    const ERROR_MORE_DATA: i32 = 234;
    const SDDL_REVISION_1: u32 = 1;
    const MAX_WINFSP_PATH_UTF16_LEN: usize = 32_768;
    const LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR: u32 = 0x0000_0100;
    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;

    #[cfg(target_arch = "x86_64")]
    const WINFSP_DLL_NAME: &str = "winfsp-x64.dll";
    #[cfg(target_arch = "aarch64")]
    const WINFSP_DLL_NAME: &str = "winfsp-a64.dll";
    #[cfg(target_arch = "x86")]
    const WINFSP_DLL_NAME: &str = "winfsp-x86.dll";

    // `HKEY_LOCAL_MACHINE` is `(HKEY)(ULONG_PTR)((LONG)0x80000002)` -> sign-extended on x64.
    pub(super) const HKEY_LOCAL_MACHINE: *mut c_void =
        (0x8000_0002u32 as i32 as isize) as *mut c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExW(
            lp_lib_file_name: *const u16,
            h_file: *mut c_void,
            dw_flags: u32,
        ) -> *mut c_void;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const c_char) -> *mut c_void;
        fn FreeLibrary(h_lib_module: *mut c_void) -> i32;
        fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
        fn GetLastError() -> u32;
    }

    #[repr(C)]
    struct ServiceStatus {
        dw_service_type: u32,
        dw_current_state: u32,
        dw_controls_accepted: u32,
        dw_win32_exit_code: u32,
        dw_service_specific_exit_code: u32,
        dw_check_point: u32,
        dw_wait_hint: u32,
    }

    #[repr(C)]
    struct QueryServiceConfigW {
        dw_service_type: u32,
        dw_start_type: u32,
        dw_error_control: u32,
        lp_binary_path_name: *mut u16,
        lp_load_order_group: *mut u16,
        dw_tag_id: u32,
        lp_dependencies: *mut u16,
        lp_service_start_name: *mut u16,
        lp_display_name: *mut u16,
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegGetValueW(
            hkey: *mut c_void,
            lp_sub_key: *const u16,
            lp_value: *const u16,
            dw_flags: u32,
            pdw_type: *mut u32,
            pv_data: *mut c_void,
            pcb_data: *mut u32,
        ) -> i32;

        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            string_security_descriptor: *const u16,
            string_sd_revision: u32,
            security_descriptor: *mut *mut c_void,
            security_descriptor_size: *mut u32,
        ) -> i32;

        fn OpenSCManagerW(
            lp_machine_name: *const u16,
            lp_database_name: *const u16,
            dw_desired_access: u32,
        ) -> *mut c_void;

        fn OpenServiceW(
            h_sc_manager: *mut c_void,
            lp_service_name: *const u16,
            dw_desired_access: u32,
        ) -> *mut c_void;

        fn QueryServiceStatus(
            h_service: *mut c_void,
            lp_service_status: *mut ServiceStatus,
        ) -> i32;

        fn QueryServiceConfigW(
            h_service: *mut c_void,
            lp_service_config: *mut c_void,
            cb_buf_size: u32,
            pcb_bytes_needed: *mut u32,
        ) -> i32;

        fn CloseServiceHandle(h_sc_object: *mut c_void) -> i32;
    }

    pub(super) fn query_winfsp_driver_state_scm() -> super::WinFspDriverState {
        const SC_MANAGER_CONNECT: u32 = 0x0001;
        const SERVICE_QUERY_CONFIG: u32 = 0x0001;
        const SERVICE_QUERY_STATUS: u32 = 0x0004;
        const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
        const ERROR_SERVICE_DOES_NOT_EXIST: u32 = 1060;
        const MAX_SERVICE_CONFIG_BYTES: usize = 64 * 1024;

        let Some(dll) = find_winfsp_dll_path_windows() else {
            return super::WinFspDriverState::NotRegistered;
        };
        let svc_name: Vec<u16> = super::winfsp_service_name(&dll)
            .encode_utf16()
            .chain([0])
            .collect();
        unsafe {
            let scm = OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT);
            if scm.is_null() {
                return super::WinFspDriverState::Unknown;
            }
            let mut svc = OpenServiceW(
                scm,
                svc_name.as_ptr(),
                SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG,
            );
            let mut can_query_config = true;
            if svc.is_null() {
                let err = GetLastError();
                if err == ERROR_SERVICE_DOES_NOT_EXIST {
                    CloseServiceHandle(scm);
                    return super::WinFspDriverState::NotRegistered;
                }
                // Retry with status-only access in case hardened ACLs restrict config queries.
                svc = OpenServiceW(scm, svc_name.as_ptr(), SERVICE_QUERY_STATUS);
                can_query_config = false;
                if svc.is_null() {
                    let err2 = GetLastError();
                    CloseServiceHandle(scm);
                    return if err2 == ERROR_SERVICE_DOES_NOT_EXIST {
                        super::WinFspDriverState::NotRegistered
                    } else {
                        super::WinFspDriverState::Unknown
                    };
                }
            }

            let mut start_type: Option<u32> = None;
            if can_query_config {
                let mut needed: u32 = 0;
                let ok_probe = QueryServiceConfigW(svc, ptr::null_mut(), 0, &mut needed);
                if ok_probe == 0
                    && GetLastError() == ERROR_INSUFFICIENT_BUFFER
                    && needed as usize >= std::mem::size_of::<QueryServiceConfigW>()
                    && (needed as usize) <= MAX_SERVICE_CONFIG_BYTES
                {
                    let words = (needed as usize).div_ceil(std::mem::size_of::<u64>());
                    let mut buf = vec![0u64; words];
                    let mut needed2: u32 = 0;
                    if QueryServiceConfigW(
                        svc,
                        buf.as_mut_ptr().cast::<c_void>(),
                        (buf.len() * std::mem::size_of::<u64>()) as u32,
                        &mut needed2,
                    ) != 0
                    {
                        let cfg = &*(buf.as_ptr().cast::<QueryServiceConfigW>());
                        start_type = Some(cfg.dw_start_type);
                    }
                }
            }

            let mut status = ServiceStatus {
                dw_service_type: 0,
                dw_current_state: 0,
                dw_controls_accepted: 0,
                dw_win32_exit_code: 0,
                dw_service_specific_exit_code: 0,
                dw_check_point: 0,
                dw_wait_hint: 0,
            };
            let ok_status = QueryServiceStatus(svc, &mut status);
            CloseServiceHandle(svc);
            CloseServiceHandle(scm);

            if ok_status == 0 {
                return super::WinFspDriverState::Unknown;
            }
            super::classify_winfsp_service_status(
                status.dw_current_state,
                status.dw_win32_exit_code,
                start_type,
            )
        }
    }

    type FspFileSystemCreateFn = unsafe extern "C" fn(
        *const u16,
        *const FspFsctlVolumeParams,
        *const FspFileSystemInterface,
        *mut *mut FspFileSystemHeader,
    ) -> NtStatus;
    type FspFileSystemDeleteFn = unsafe extern "C" fn(*mut FspFileSystemHeader);
    type FspFileSystemSetMountPointFn =
        unsafe extern "C" fn(*mut FspFileSystemHeader, *const u16) -> NtStatus;
    type FspFileSystemRemoveMountPointFn = unsafe extern "C" fn(*mut FspFileSystemHeader);
    type FspFileSystemStartDispatcherFn =
        unsafe extern "C" fn(*mut FspFileSystemHeader, u32) -> NtStatus;
    type FspFileSystemStopDispatcherFn = unsafe extern "C" fn(*mut FspFileSystemHeader);
    pub(super) type FspFileSystemAddDirInfoFn =
        unsafe extern "C" fn(*const FspFsctlDirInfoHeader, *mut c_void, u32, *mut u32) -> u8;

    #[derive(Clone, Copy)]
    pub(super) struct WinFspApi {
        pub(super) create: FspFileSystemCreateFn,
        pub(super) delete: FspFileSystemDeleteFn,
        pub(super) set_mount_point: FspFileSystemSetMountPointFn,
        pub(super) remove_mount_point: FspFileSystemRemoveMountPointFn,
        pub(super) start_dispatcher: FspFileSystemStartDispatcherFn,
        pub(super) stop_dispatcher: FspFileSystemStopDispatcherFn,
        pub(super) add_dir_info: FspFileSystemAddDirInfoFn,
    }

    pub(super) struct WinFspContext {
        state: WinFspFsState,
        security_descriptor: Vec<u8>,
        add_dir_info: FspFileSystemAddDirInfoFn,
    }

    #[repr(C, align(8))]
    struct DirInfoStackBuf {
        bytes: [u8; std::mem::size_of::<FspFsctlDirInfoHeader>() + 260 * 2],
    }

    // WinFsp keeps a raw pointer to `Interface` until `FspFileSystemDelete`; `'static` guarantees
    // it outlives every mounted filesystem instance.
    static GLAMOUR_WINFSP_INTERFACE: FspFileSystemInterface = FspFileSystemInterface {
        get_volume_info: Some(cb_get_volume_info),
        set_volume_label: Some(cb_read_only_set_volume_label),
        get_security_by_name: Some(cb_get_security_by_name),
        // WinFsp's `FspFileSystemOpCreate` checks that `Create`, `Open`, AND `Overwrite` are
        // non-NULL before dispatching even `FILE_OPEN` requests.
        create: Some(cb_read_only_create),
        open: Some(cb_open),
        overwrite: Some(cb_read_only_overwrite),
        cleanup: None,
        close: Some(cb_close),
        read: Some(cb_read),
        write: Some(cb_read_only_write),
        flush: Some(cb_flush),
        get_file_info: Some(cb_get_file_info),
        set_basic_info: Some(cb_read_only_set_basic_info),
        set_file_size: Some(cb_read_only_set_file_size),
        can_delete: Some(cb_read_only_can_delete),
        rename: Some(cb_read_only_rename),
        get_security: Some(cb_get_security),
        set_security: Some(cb_read_only_set_security),
        read_directory: Some(cb_read_directory),
        resolve_reparse_points: None,
        get_reparse_point: None,
        set_reparse_point: None,
        delete_reparse_point: None,
        get_stream_info: None,
        get_dir_info_by_name: None,
        control: None,
        set_delete: None,
        create_ex: None,
        overwrite_ex: None,
        get_ea: None,
        set_ea: None,
        obsolete0: None,
        dispatcher_stopped: None,
        reserved: [None; 31],
    };

    pub(super) unsafe fn free_library(module: *mut c_void) {
        if !module.is_null() {
            unsafe {
                let _ = FreeLibrary(module);
            }
        }
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        let mut out: Vec<u16> = s.encode_utf16().collect();
        out.push(0);
        out
    }

    unsafe fn decode_wide_ptr(ptr: *const u16) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        let mut len = 0usize;
        while len < MAX_WINFSP_PATH_UTF16_LEN {
            // SAFETY: Caller supplies a NUL-terminated UTF-16 string from WinFsp.
            let ch = unsafe { *ptr.add(len) };
            if ch == 0 {
                break;
            }
            len += 1;
        }
        // SAFETY: `len` units up to the NUL terminator are readable.
        let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
        Some(String::from_utf16_lossy(slice))
    }

    fn reg_read_hklm_string(subkey: &str, value_name: &str) -> Option<PathBuf> {
        let subkey_w = to_wide_null(subkey);
        let value_w = to_wide_null(value_name);
        let mut buf: Vec<u16> = vec![0u16; 512];
        let mut cb_data = (buf.len() * 2) as u32;

        let mut status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                subkey_w.as_ptr(),
                value_w.as_ptr(),
                RRF_RT_REG_SZ,
                ptr::null_mut(),
                buf.as_mut_ptr() as *mut c_void,
                &mut cb_data,
            )
        };

        if status == ERROR_MORE_DATA && cb_data > 0 {
            let units = (cb_data as usize).div_ceil(2);
            buf.resize(units, 0);
            cb_data = (buf.len() * 2) as u32;
            status = unsafe {
                RegGetValueW(
                    HKEY_LOCAL_MACHINE,
                    subkey_w.as_ptr(),
                    value_w.as_ptr(),
                    RRF_RT_REG_SZ,
                    ptr::null_mut(),
                    buf.as_mut_ptr() as *mut c_void,
                    &mut cb_data,
                )
            };
        }

        if status != ERROR_SUCCESS || cb_data == 0 {
            return None;
        }

        let valid_units = (cb_data as usize / 2).min(buf.len());
        buf.truncate(valid_units);
        while buf.last() == Some(&0) {
            buf.pop();
        }
        if buf.is_empty() {
            return None;
        }

        Some(PathBuf::from(OsString::from_wide(&buf)))
    }

    pub(super) fn find_winfsp_dll_path_windows() -> Option<PathBuf> {
        // 1. Official WinFsp `FspLoad` registry location (`HKLM\SOFTWARE\WOW6432Node\WinFsp`),
        //    plus native `HKLM\SOFTWARE\WinFsp` fallback.
        for subkey in [r"SOFTWARE\WOW6432Node\WinFsp", r"SOFTWARE\WinFsp"] {
            if let Some(install_dir) = reg_read_hklm_string(subkey, "InstallDir") {
                let candidate = install_dir.join("bin").join(WINFSP_DLL_NAME);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }

        // 2. Standard MSI install path fallbacks.
        for base in [r"C:\Program Files (x86)\WinFsp", r"C:\Program Files\WinFsp"] {
            let candidate = Path::new(base).join("bin").join(WINFSP_DLL_NAME);
            if candidate.is_file() {
                return Some(candidate);
            }
        }

        None
    }

    fn load_winfsp_library() -> std::result::Result<(*mut c_void, WinFspApi), String> {
        let Some(dll_path) = find_winfsp_dll_path_windows() else {
            return Err(
                "WinFsp live mount driver is not installed; falling back to static local-only mode"
                    .into(),
            );
        };
        let mut path_w: Vec<u16> = dll_path.as_os_str().encode_wide().collect();
        path_w.push(0);
        let module = unsafe {
            LoadLibraryExW(
                path_w.as_ptr(),
                ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            return Err(format!(
                "Failed to load {WINFSP_DLL_NAME} from {}; falling back to static local-only mode",
                dll_path.display()
            ));
        }

        unsafe fn load_sym<T>(
            module: *mut c_void,
            name_nul: &'static [u8],
        ) -> std::result::Result<T, String> {
            let proc = unsafe { GetProcAddress(module, name_nul.as_ptr() as *const c_char) };
            if proc.is_null() {
                let name = String::from_utf8_lossy(&name_nul[..name_nul.len().saturating_sub(1)]);
                return Err(format!("{WINFSP_DLL_NAME} missing required symbol '{name}'"));
            }
            // SAFETY: `proc` is a valid non-null function pointer from WinFsp DLL matching
            // WinFsp v2.2's C ABI signature `T`.
            Ok(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&proc) })
        }

        let api_res = (|| -> std::result::Result<WinFspApi, String> {
            unsafe {
                Ok(WinFspApi {
                    create: load_sym(module, b"FspFileSystemCreate\0")?,
                    delete: load_sym(module, b"FspFileSystemDelete\0")?,
                    set_mount_point: load_sym(module, b"FspFileSystemSetMountPoint\0")?,
                    remove_mount_point: load_sym(module, b"FspFileSystemRemoveMountPoint\0")?,
                    start_dispatcher: load_sym(module, b"FspFileSystemStartDispatcher\0")?,
                    stop_dispatcher: load_sym(module, b"FspFileSystemStopDispatcher\0")?,
                    add_dir_info: load_sym(module, b"FspFileSystemAddDirInfo\0")?,
                })
            }
        })();

        match api_res {
            Ok(api) => Ok((module, api)),
            Err(e) => {
                unsafe { free_library(module) };
                Err(e)
            }
        }
    }

    fn build_readonly_security_descriptor() -> std::result::Result<Vec<u8>, String> {
        // WinFsp's `AccessCheck` requires Owner + Group + DACL (`O:...G:...D:...`).
        // `FRFX` grants Everyone (`WD`) read + traverse + list + read-attributes.
        for sddl in [
            "O:BAG:BAD:P(A;;FRFX;;;WD)",
            "O:SYG:SYD:P(A;;FRFX;;;WD)",
            "D:P(A;;FRFX;;;WD)",
        ] {
            let sddl_w = to_wide_null(sddl);
            let mut sd_ptr: *mut c_void = ptr::null_mut();
            let mut sd_len: u32 = 0;
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl_w.as_ptr(),
                    SDDL_REVISION_1,
                    &mut sd_ptr,
                    &mut sd_len,
                )
            };
            if ok != 0 && !sd_ptr.is_null() && sd_len > 0 {
                let bytes =
                    unsafe { std::slice::from_raw_parts(sd_ptr as *const u8, sd_len as usize) }
                        .to_vec();
                unsafe {
                    let _ = LocalFree(sd_ptr);
                }
                return Ok(bytes);
            }
            if !sd_ptr.is_null() {
                unsafe {
                    let _ = LocalFree(sd_ptr);
                }
            }
        }
        Err("ConvertStringSecurityDescriptorToSecurityDescriptorW failed for WinFsp SD".into())
    }

    pub(super) fn mount_winfsp(
        bank: Arc<VirtualVpkBank>,
        mountpoint: &Path,
    ) -> std::result::Result<WinFspMountHandle, String> {
        let normalized_mp = normalize_winfsp_mountpoint(mountpoint);
        let mp_w = to_wide_null(&normalized_mp);
        let (module, api) = load_winfsp_library()?;
        let security_descriptor = match build_readonly_security_descriptor() {
            Ok(sd) => sd,
            Err(e) => {
                unsafe { free_library(module) };
                return Err(e);
            }
        };

        let state = WinFspFsState::new(Arc::clone(&bank));
        let volume_params = state.build_volume_params();
        let device_path_w = to_wide_null("WinFsp.Disk");
        let mut fs: *mut FspFileSystemHeader = ptr::null_mut();

        let status = unsafe {
            (api.create)(
                device_path_w.as_ptr(),
                &volume_params,
                &GLAMOUR_WINFSP_INTERFACE,
                &mut fs,
            )
        };
        if status < 0 || fs.is_null() {
            unsafe { free_library(module) };
            return Err(format!(
                "FspFileSystemCreate failed (NTSTATUS 0x{:08X}; is WinFsp driver service running?)",
                status as u32
            ));
        }

        let ctx_ptr = Box::into_raw(Box::new(WinFspContext {
            state,
            security_descriptor,
            add_dir_info: api.add_dir_info,
        }));
        unsafe {
            (*fs).user_context = ctx_ptr as *mut c_void;
        }

        let status = unsafe { (api.set_mount_point)(fs, mp_w.as_ptr()) };
        if status < 0 {
            unsafe {
                (api.delete)(fs);
                drop(Box::from_raw(ctx_ptr));
                free_library(module);
            }
            return Err(format!(
                "FspFileSystemSetMountPoint('{}') failed (NTSTATUS 0x{:08X})",
                normalized_mp, status as u32
            ));
        }

        let status = unsafe { (api.start_dispatcher)(fs, DISPATCHER_THREAD_COUNT) };
        if status < 0 {
            unsafe {
                (api.remove_mount_point)(fs);
                (api.delete)(fs);
                drop(Box::from_raw(ctx_ptr));
                free_library(module);
            }
            return Err(format!(
                "FspFileSystemStartDispatcher failed (NTSTATUS 0x{:08X})",
                status as u32
            ));
        }

        let mut handle = WinFspMountHandle {
            bank: Arc::clone(&bank),
            module,
            api,
            fs,
            ctx_ptr,
            stopped: false,
        };

        let expected_dir_len = bank.dir_vpk_bytes.len() as u64;
        let first_chunk = bank
            .chunks
            .iter()
            .find(|c| c.total_size > 0)
            .map(|c| (c.file_name.as_str(), c.total_size));

        if let Err(e) =
            probe_dir_and_chunk_read(Path::new(&normalized_mp), expected_dir_len, first_chunk)
        {
            handle.stop();
            return Err(format!("WinFsp live mount probe failed: {e}"));
        }
        // Clear read tracker and log entries caused by the startup probe so the first hero
        // chunk does not look already-read before Deadlock opens it.
        handle.bank.clear_probe_read_state();

        Ok(handle)
    }

    unsafe fn ctx_from_fs<'a>(fs: *mut FspFileSystemHeader) -> Option<&'a WinFspContext> {
        if fs.is_null() {
            return None;
        }
        // SAFETY: `user_context` was initialized to `Box::into_raw(WinFspContext)` before
        // `FspFileSystemStartDispatcher` and stays alive until after `FspFileSystemStopDispatcher`.
        let ptr = unsafe { (*fs).user_context as *const WinFspContext };
        unsafe { ptr.as_ref() }
    }

    unsafe fn copy_security_descriptor(
        sd: &[u8],
        dst: *mut c_void,
        p_size: *mut usize,
    ) -> NtStatus {
        if p_size.is_null() {
            return STATUS_SUCCESS;
        }
        let avail = unsafe { *p_size };
        if avail < sd.len() {
            unsafe { *p_size = sd.len() };
            return STATUS_BUFFER_OVERFLOW;
        }
        unsafe { *p_size = sd.len() };
        if !dst.is_null() {
            unsafe {
                ptr::copy_nonoverlapping(sd.as_ptr(), dst as *mut u8, sd.len());
            }
        }
        STATUS_SUCCESS
    }

    unsafe extern "C" fn cb_get_volume_info(
        file_system: *mut FspFileSystemHeader,
        volume_info: *mut FspFsctlVolumeInfo,
    ) -> NtStatus {
        catch_unwind(AssertUnwindSafe(|| {
            if volume_info.is_null() {
                return STATUS_INVALID_PARAMETER;
            }
            let Some(ctx) = (unsafe { ctx_from_fs(file_system) }) else {
                return STATUS_INTERNAL_ERROR;
            };
            unsafe {
                *volume_info = ctx.state.volume_info();
            }
            STATUS_SUCCESS
        }))
        .unwrap_or(STATUS_INTERNAL_ERROR)
    }

    unsafe extern "C" fn cb_get_security_by_name(
        file_system: *mut FspFileSystemHeader,
        file_name: *mut u16,
        p_file_attributes: *mut u32,
        security_descriptor: *mut c_void,
        p_security_descriptor_size: *mut usize,
    ) -> NtStatus {
        catch_unwind(AssertUnwindSafe(|| {
            let Some(ctx) = (unsafe { ctx_from_fs(file_system) }) else {
                return STATUS_INTERNAL_ERROR;
            };
            let Some(path) = (unsafe { decode_wide_ptr(file_name) }) else {
                return STATUS_OBJECT_NAME_INVALID;
            };
            let node = match ctx.state.resolve_path(&path) {
                Ok(n) => n,
                Err(status) => return status,
            };
            if !p_file_attributes.is_null() {
                unsafe {
                    *p_file_attributes = ctx.state.file_attributes(node);
                }
            }
            unsafe {
                copy_security_descriptor(
                    &ctx.security_descriptor,
                    security_descriptor,
                    p_security_descriptor_size,
                )
            }
        }))
        .unwrap_or(STATUS_INTERNAL_ERROR)
    }

    unsafe extern "C" fn cb_open(
        file_system: *mut FspFileSystemHeader,
        file_name: *mut u16,
        create_options: u32,
        _granted_access: u32,
        p_file_context: *mut *mut c_void,
        file_info: *mut FspFsctlFileInfo,
    ) -> NtStatus {
        catch_unwind(AssertUnwindSafe(|| {
            if p_file_context.is_null() || file_info.is_null() {
                return STATUS_INVALID_PARAMETER;
            }
            let Some(ctx) = (unsafe { ctx_from_fs(file_system) }) else {
                return STATUS_INTERNAL_ERROR;
            };
            let Some(path) = (unsafe { decode_wide_ptr(file_name) }) else {
                return STATUS_OBJECT_NAME_INVALID;
            };
            let node = match ctx.state.resolve_path(&path) {
                Ok(n) => n,
                Err(status) => return status,
            };
            if let Err(status) = validate_open_options(node, create_options) {
                return status;
            }
            let Some(info) = ctx.state.file_info(node) else {
                return STATUS_OBJECT_NAME_NOT_FOUND;
            };
            unsafe {
                *p_file_context = node.to_context_token() as *mut c_void;
                *file_info = info;
            }
            STATUS_SUCCESS
        }))
        .unwrap_or(STATUS_INTERNAL_ERROR)
    }

    unsafe extern "C" fn cb_close(
        _file_system: *mut FspFileSystemHeader,
        _file_context: *mut c_void,
    ) {
        // FileContext is a stateless non-null integer token; nothing to free.
    }

    unsafe extern "C" fn cb_flush(
        file_system: *mut FspFileSystemHeader,
        file_context: *mut c_void,
        file_info: *mut FspFsctlFileInfo,
    ) -> NtStatus {
        catch_unwind(AssertUnwindSafe(|| {
            if file_context.is_null() {
                return STATUS_SUCCESS;
            }
            let Some(ctx) = (unsafe { ctx_from_fs(file_system) }) else {
                return STATUS_INTERNAL_ERROR;
            };
            if !file_info.is_null() {
                let Some(node) =
                    WinFspNode::from_context_token(file_context as usize, ctx.state.bank().chunks.len())
                else {
                    return STATUS_INVALID_PARAMETER;
                };
                if let Some(info) = ctx.state.file_info(node) {
                    unsafe {
                        *file_info = info;
                    }
                }
            }
            STATUS_SUCCESS
        }))
        .unwrap_or(STATUS_INTERNAL_ERROR)
    }

    unsafe extern "C" fn cb_get_file_info(
        file_system: *mut FspFileSystemHeader,
        file_context: *mut c_void,
        file_info: *mut FspFsctlFileInfo,
    ) -> NtStatus {
        catch_unwind(AssertUnwindSafe(|| {
            if file_info.is_null() {
                return STATUS_INVALID_PARAMETER;
            }
            let Some(ctx) = (unsafe { ctx_from_fs(file_system) }) else {
                return STATUS_INTERNAL_ERROR;
            };
            let Some(node) =
                WinFspNode::from_context_token(file_context as usize, ctx.state.bank().chunks.len())
            else {
                return STATUS_INVALID_PARAMETER;
            };
            let Some(info) = ctx.state.file_info(node) else {
                return STATUS_OBJECT_NAME_NOT_FOUND;
            };
            unsafe {
                *file_info = info;
            }
            STATUS_SUCCESS
        }))
        .unwrap_or(STATUS_INTERNAL_ERROR)
    }

    unsafe extern "C" fn cb_get_security(
        file_system: *mut FspFileSystemHeader,
        file_context: *mut c_void,
        security_descriptor: *mut c_void,
        p_security_descriptor_size: *mut usize,
    ) -> NtStatus {
        catch_unwind(AssertUnwindSafe(|| {
            if p_security_descriptor_size.is_null() {
                return STATUS_INVALID_PARAMETER;
            }
            let Some(ctx) = (unsafe { ctx_from_fs(file_system) }) else {
                return STATUS_INTERNAL_ERROR;
            };
            if WinFspNode::from_context_token(file_context as usize, ctx.state.bank().chunks.len())
                .is_none()
            {
                return STATUS_INVALID_PARAMETER;
            }
            unsafe {
                copy_security_descriptor(
                    &ctx.security_descriptor,
                    security_descriptor,
                    p_security_descriptor_size,
                )
            }
        }))
        .unwrap_or(STATUS_INTERNAL_ERROR)
    }

    unsafe extern "C" fn cb_read(
        file_system: *mut FspFileSystemHeader,
        file_context: *mut c_void,
        buffer: *mut c_void,
        offset: u64,
        length: u32,
        p_bytes_transferred: *mut u32,
    ) -> NtStatus {
        catch_unwind(AssertUnwindSafe(|| {
            if p_bytes_transferred.is_null() {
                return STATUS_INVALID_PARAMETER;
            }
            unsafe {
                *p_bytes_transferred = 0;
            }
            let Some(ctx) = (unsafe { ctx_from_fs(file_system) }) else {
                return STATUS_INTERNAL_ERROR;
            };
            let Some(node) =
                WinFspNode::from_context_token(file_context as usize, ctx.state.bank().chunks.len())
            else {
                return STATUS_INVALID_PARAMETER;
            };
            if matches!(node, WinFspNode::Root) {
                return STATUS_INVALID_PARAMETER;
            }
            if length == 0 {
                let Some(size) = ctx.state.file_size(node) else {
                    return STATUS_INVALID_PARAMETER;
                };
                return if offset >= size {
                    STATUS_END_OF_FILE
                } else {
                    STATUS_SUCCESS
                };
            }
            if buffer.is_null() {
                return STATUS_INVALID_PARAMETER;
            }

            let dst = unsafe { std::slice::from_raw_parts_mut(buffer as *mut u8, length as usize) };
            match ctx.state.read_node(node, offset, dst) {
                Ok(n) => {
                    unsafe {
                        *p_bytes_transferred = n as u32;
                    }
                    STATUS_SUCCESS
                }
                Err(status) => {
                    unsafe {
                        *p_bytes_transferred = 0;
                    }
                    status
                }
            }
        }))
        .unwrap_or(STATUS_INTERNAL_ERROR)
    }

    unsafe extern "C" fn cb_read_directory(
        file_system: *mut FspFileSystemHeader,
        file_context: *mut c_void,
        _pattern: *mut u16,
        marker: *mut u16,
        buffer: *mut c_void,
        length: u32,
        p_bytes_transferred: *mut u32,
    ) -> NtStatus {
        catch_unwind(AssertUnwindSafe(|| {
            if p_bytes_transferred.is_null() {
                return STATUS_INVALID_PARAMETER;
            }
            unsafe {
                *p_bytes_transferred = 0;
            }
            if buffer.is_null() && length > 0 {
                return STATUS_INVALID_PARAMETER;
            }
            let Some(ctx) = (unsafe { ctx_from_fs(file_system) }) else {
                return STATUS_INTERNAL_ERROR;
            };
            let Some(node) =
                WinFspNode::from_context_token(file_context as usize, ctx.state.bank().chunks.len())
            else {
                return STATUS_INVALID_PARAMETER;
            };
            if !matches!(node, WinFspNode::Root) {
                return STATUS_NOT_A_DIRECTORY;
            }

            let marker_str = unsafe { decode_wide_ptr(marker) };
            let remaining = ctx.state.entries_after_marker(marker_str.as_deref());
            let mut stack_buf = DirInfoStackBuf {
                bytes: [0u8; std::mem::size_of::<FspFsctlDirInfoHeader>() + 260 * 2],
            };
            let hdr_size = std::mem::size_of::<FspFsctlDirInfoHeader>();

            for entry in remaining {
                if entry.utf16_name.len() > 260 {
                    continue;
                }
                let Some(info) = ctx.state.file_info(entry.node) else {
                    continue;
                };
                let entry_size = (hdr_size + entry.utf16_name.len() * 2) as u16;
                let header = FspFsctlDirInfoHeader {
                    size: entry_size,
                    _pad0: [0u8; 6],
                    file_info: info,
                    padding: [0u8; 24],
                };
                unsafe {
                    ptr::write(
                        stack_buf.bytes.as_mut_ptr() as *mut FspFsctlDirInfoHeader,
                        header,
                    );
                    let name_dst = stack_buf.bytes.as_mut_ptr().add(hdr_size) as *mut u16;
                    ptr::copy_nonoverlapping(
                        entry.utf16_name.as_ptr(),
                        name_dst,
                        entry.utf16_name.len(),
                    );
                    let added = (ctx.add_dir_info)(
                        stack_buf.bytes.as_ptr() as *const FspFsctlDirInfoHeader,
                        buffer,
                        length,
                        p_bytes_transferred,
                    );
                    if added == 0 {
                        // Buffer full; WinFsp will resume with `Marker` set to the last added name.
                        return STATUS_SUCCESS;
                    }
                }
            }

            // Signal end of directory listing.
            unsafe {
                let _ = (ctx.add_dir_info)(ptr::null(), buffer, length, p_bytes_transferred);
            }
            STATUS_SUCCESS
        }))
        .unwrap_or(STATUS_INTERNAL_ERROR)
    }

    unsafe extern "C" fn cb_read_only_set_volume_label(
        _file_system: *mut FspFileSystemHeader,
        _volume_label: *mut u16,
        _volume_info: *mut FspFsctlVolumeInfo,
    ) -> NtStatus {
        STATUS_MEDIA_WRITE_PROTECTED
    }

    unsafe extern "C" fn cb_read_only_create(
        _file_system: *mut FspFileSystemHeader,
        _file_name: *mut u16,
        _create_options: u32,
        _granted_access: u32,
        _file_attributes: u32,
        _security_descriptor: *mut c_void,
        _allocation_size: u64,
        _p_file_context: *mut *mut c_void,
        _file_info: *mut FspFsctlFileInfo,
    ) -> NtStatus {
        STATUS_MEDIA_WRITE_PROTECTED
    }

    unsafe extern "C" fn cb_read_only_overwrite(
        _file_system: *mut FspFileSystemHeader,
        _file_context: *mut c_void,
        _file_attributes: u32,
        _replace_file_attributes: u8,
        _allocation_size: u64,
        _file_info: *mut FspFsctlFileInfo,
    ) -> NtStatus {
        STATUS_MEDIA_WRITE_PROTECTED
    }

    unsafe extern "C" fn cb_read_only_write(
        _file_system: *mut FspFileSystemHeader,
        _file_context: *mut c_void,
        _buffer: *mut c_void,
        _offset: u64,
        _length: u32,
        _write_to_end_of_file: u8,
        _constrained_io: u8,
        _p_bytes_transferred: *mut u32,
        _file_info: *mut FspFsctlFileInfo,
    ) -> NtStatus {
        STATUS_MEDIA_WRITE_PROTECTED
    }

    unsafe extern "C" fn cb_read_only_set_basic_info(
        _file_system: *mut FspFileSystemHeader,
        _file_context: *mut c_void,
        _file_attributes: u32,
        _creation_time: u64,
        _last_access_time: u64,
        _last_write_time: u64,
        _change_time: u64,
        _file_info: *mut FspFsctlFileInfo,
    ) -> NtStatus {
        STATUS_MEDIA_WRITE_PROTECTED
    }

    unsafe extern "C" fn cb_read_only_set_file_size(
        _file_system: *mut FspFileSystemHeader,
        _file_context: *mut c_void,
        _new_size: u64,
        _set_allocation_size: u8,
        _file_info: *mut FspFsctlFileInfo,
    ) -> NtStatus {
        STATUS_MEDIA_WRITE_PROTECTED
    }

    unsafe extern "C" fn cb_read_only_can_delete(
        _file_system: *mut FspFileSystemHeader,
        _file_context: *mut c_void,
        _file_name: *mut u16,
    ) -> NtStatus {
        STATUS_MEDIA_WRITE_PROTECTED
    }

    unsafe extern "C" fn cb_read_only_rename(
        _file_system: *mut FspFileSystemHeader,
        _file_context: *mut c_void,
        _file_name: *mut u16,
        _new_file_name: *mut u16,
        _replace_if_exists: u8,
    ) -> NtStatus {
        STATUS_MEDIA_WRITE_PROTECTED
    }

    unsafe extern "C" fn cb_read_only_set_security(
        _file_system: *mut FspFileSystemHeader,
        _file_context: *mut c_void,
        _security_information: u32,
        _modification_descriptor: *mut c_void,
    ) -> NtStatus {
        STATUS_MEDIA_WRITE_PROTECTED
    }

    #[cfg(test)]
    mod tests {
        use super::HKEY_LOCAL_MACHINE;

        #[test]
        fn hkey_local_machine_is_sign_extended_on_64_bit() {
            #[cfg(target_pointer_width = "64")]
            assert_eq!(HKEY_LOCAL_MACHINE as u64, 0xFFFF_FFFF_8000_0002u64);
        }
    }
}

#[cfg(test)]
mod winfsp_driver_state_tests {
    use super::{WinFspDriverState, classify_winfsp_service_status, parse_winfsp_sc_output};

    #[test]
    fn selects_the_active_winfsp_instance_or_legacy_service() {
        use super::winfsp_service_name;
        use std::path::Path;

        assert_eq!(
            winfsp_service_name(Path::new("WinFsp/SxS/sxs.123ABC/bin/winfsp-x64.dll")),
            "WinFsp+123ABC"
        );
        assert_eq!(
            winfsp_service_name(Path::new("WinFsp/bin/winfsp-x64.dll")),
            "WinFsp"
        );
        assert_eq!(
            winfsp_service_name(Path::new("other/sxs.old/bin/winfsp-x64.dll")),
            "WinFsp"
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolves_bin_link_and_prefers_winfsp_sxs_file() {
        use std::fs;

        let root = std::env::temp_dir().join(format!("glamour-sxs-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let bin = root.join("SxS/sxs.123ABC/bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join("winfsp-x64.dll"), []).unwrap();
        std::os::unix::fs::symlink(&bin, root.join("bin")).unwrap();
        let dll = root.join("bin/winfsp-x64.dll");
        assert_eq!(super::winfsp_service_name(&dll), "WinFsp+123ABC");
        fs::write(bin.join("winfsp.sxs"), "456DEF\r\n").unwrap();
        assert_eq!(super::winfsp_service_name(&dll), "WinFsp+456DEF");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn classifies_win32_scm_service_status_locale_independently() {
        assert_eq!(
            classify_winfsp_service_status(4, 0, Some(3)),
            WinFspDriverState::Running
        );
        assert_eq!(
            classify_winfsp_service_status(2, 0, Some(3)),
            WinFspDriverState::Running
        );
        assert_eq!(
            classify_winfsp_service_status(1, 0, Some(3)),
            WinFspDriverState::OnDemandReady
        );
        assert_eq!(
            classify_winfsp_service_status(1, 1077, Some(3)),
            WinFspDriverState::OnDemandReady
        );
        assert_eq!(
            classify_winfsp_service_status(1, 1077, Some(4)),
            WinFspDriverState::Disabled
        );
        assert_eq!(
            classify_winfsp_service_status(1, 577, Some(3)),
            WinFspDriverState::LoadError(577)
        );
        assert_eq!(
            classify_winfsp_service_status(1, 0, None),
            WinFspDriverState::OnDemandReady
        );
    }

    #[test]
    fn parses_running_on_demand_disabled_missing_and_error_states() {
        let running = "\
SERVICE_NAME: WinFsp
        TYPE               : 2  FILE_SYSTEM_DRIVER
        STATE              : 4  RUNNING
        WIN32_EXIT_CODE    : 0  (0x0)
";
        assert_eq!(
            parse_winfsp_sc_output(true, running, Some("START_TYPE : 3 DEMAND_START")),
            WinFspDriverState::Running
        );

        let never_started = "\
SERVICE_NAME: WinFsp
        TYPE               : 2  FILE_SYSTEM_DRIVER
        STATE              : 1  STOPPED
        WIN32_EXIT_CODE    : 1077  (0x435)
";
        assert_eq!(
            parse_winfsp_sc_output(true, never_started, Some("START_TYPE : 3 DEMAND_START")),
            WinFspDriverState::OnDemandReady
        );
        assert!(WinFspDriverState::OnDemandReady.is_usable());

        assert_eq!(
            parse_winfsp_sc_output(true, never_started, Some("START_TYPE : 4 DISABLED")),
            WinFspDriverState::Disabled
        );
        assert!(!WinFspDriverState::Disabled.is_usable());

        let missing = "[SC] EnumQueryServicesStatus:OpenService FAILED 1060:\nThe specified service does not exist as an installed service.";
        assert_eq!(
            parse_winfsp_sc_output(false, missing, None),
            WinFspDriverState::NotRegistered
        );

        let failed_driver = "\
SERVICE_NAME: WinFsp
        TYPE               : 2  FILE_SYSTEM_DRIVER
        STATE              : 1  STOPPED
        WIN32_EXIT_CODE    : 577  (0x241)
";
        assert_eq!(
            parse_winfsp_sc_output(true, failed_driver, Some("START_TYPE : 3 DEMAND_START")),
            WinFspDriverState::LoadError(577)
        );
        assert!(!WinFspDriverState::LoadError(577).is_usable());
    }
}
