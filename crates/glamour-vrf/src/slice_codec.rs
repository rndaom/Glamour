//! Deterministic `SYNC` v1 wire framing for zstd-compressed hero VPK slices.
//!
//! Binary layout (16-byte little-endian header + single zstd frame):
//! - `[0..4]`   ASCII magic `"SYNC"` (`[0x53, 0x59, 0x4E, 0x43]`)
//! - `[4]`      version (`u8 = 1`)
//! - `[5]`      codec (`u8 = 1` for Zstd)
//! - `[6..8]`   flags (`u16 LE = 0`, reserved)
//! - `[8..16]`  uncompressed payload length (`u64 LE`, strictly `> 0`)
//! - `[16..]`   standard Zstd frame bytes (magic `0xFD2FB528`)
//!
//! Decompression enforces strict bomb resistance:
//! 1. Rejects headers declaring `uncompressed_len > max_uncompressed_bytes` immediately.
//! 2. Caps initial buffer allocation at 256 KiB regardless of the header's declared length.
//! 3. Streams through `zstd::stream::read::Decoder` wrapped in `.take(max_uncompressed_bytes + 1)`
//!    so forged headers or malicious frames can never allocate unbounded RAM.

use std::io::{Cursor, Read, Write};

use crate::{Error, Result};

/// ASCII `"SYNC"` bundle magic prefix (`[0x53, 0x59, 0x4E, 0x43]`).
pub const SYNC_MAGIC: [u8; 4] = *b"SYNC";
/// Supported `SYNC` wire header format version.
pub const SYNC_BUNDLE_VERSION: u8 = 1;
/// Codec identifier for Zstandard compression inside a `SYNC` v1 bundle.
pub const SYNC_CODEC_ZSTD: u8 = 1;
/// Fixed 16-byte header size preceding the compressed payload.
pub const SYNC_HEADER_SIZE: usize = 16;
/// Default deterministic Zstd compression level (fast encode + strong savings on 4K BC7 VPKs).
pub const DEFAULT_SYNC_ZSTD_LEVEL: i32 = 3;

const ZSTD_FRAME_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];
const STREAM_CHUNK_BYTES: usize = 64 * 1024;
const INITIAL_DECODE_CAPACITY_CAP: usize = 256 * 1024;
/// Maximum Zstd decompression window log (2^24 = 16 MiB) to bound decoder RAM on untrusted slices.
pub const MAX_SYNC_ZSTD_WINDOW_LOG: u32 = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncBundleHeader {
    pub version: u8,
    pub codec: u8,
    pub flags: u16,
    pub uncompressed_len: u64,
}

/// Returns true iff `bytes` begins with the 4-byte ASCII `"SYNC"` magic header.
pub fn is_sync_bundle(bytes: &[u8]) -> bool {
    bytes.starts_with(&SYNC_MAGIC)
}

/// Parses and validates the 16-byte `SYNC` v1 header without decompressing any payload bytes.
pub fn inspect_sync_header(bytes: &[u8]) -> Result<SyncBundleHeader> {
    if bytes.len() < SYNC_HEADER_SIZE {
        return Err(Error::InvalidVpk(format!(
            "SYNC bundle shorter than {SYNC_HEADER_SIZE}-byte header ({} bytes)",
            bytes.len()
        )));
    }
    if bytes[0..4] != SYNC_MAGIC {
        return Err(Error::InvalidVpk("invalid SYNC bundle magic".into()));
    }
    let version = bytes[4];
    if version != SYNC_BUNDLE_VERSION {
        return Err(Error::InvalidVpk(format!(
            "unsupported SYNC bundle version {version} (expected {SYNC_BUNDLE_VERSION})"
        )));
    }
    let codec = bytes[5];
    if codec != SYNC_CODEC_ZSTD {
        return Err(Error::InvalidVpk(format!(
            "unsupported SYNC bundle codec {codec} (expected {SYNC_CODEC_ZSTD})"
        )));
    }
    let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
    if flags != 0 {
        return Err(Error::InvalidVpk(format!(
            "unsupported SYNC bundle flags 0x{flags:04x} (expected 0)"
        )));
    }
    let uncompressed_len = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
    if uncompressed_len == 0 {
        return Err(Error::InvalidVpk(
            "SYNC bundle declared zero uncompressed length".into(),
        ));
    }
    Ok(SyncBundleHeader {
        version,
        codec,
        flags,
        uncompressed_len,
    })
}

/// Encodes raw bytes into a deterministic `SYNC` v1 zstd bundle using [`DEFAULT_SYNC_ZSTD_LEVEL`].
pub fn encode_sync_zstd(raw: &[u8]) -> Result<Vec<u8>> {
    encode_sync_zstd_level(raw, DEFAULT_SYNC_ZSTD_LEVEL)
}

/// Encodes raw bytes into a deterministic `SYNC` v1 zstd bundle at the specified zstd level.
pub fn encode_sync_zstd_level(raw: &[u8], level: i32) -> Result<Vec<u8>> {
    if raw.is_empty() {
        return Err(Error::InvalidVpk(
            "cannot encode empty payload as SYNC bundle".into(),
        ));
    }

    let mut out = Vec::with_capacity(SYNC_HEADER_SIZE + (raw.len() / 2).min(4 * 1024 * 1024));
    out.extend_from_slice(&SYNC_MAGIC);
    out.push(SYNC_BUNDLE_VERSION);
    out.push(SYNC_CODEC_ZSTD);
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(raw.len() as u64).to_le_bytes());

    let mut encoder = zstd::stream::write::Encoder::new(out, level)?;
    if level >= 19 {
        let needed_wlog = raw
            .len()
            .next_power_of_two()
            .trailing_zeros()
            .clamp(10, MAX_SYNC_ZSTD_WINDOW_LOG);
        encoder.window_log(needed_wlog)?;
    }
    encoder.set_pledged_src_size(Some(raw.len() as u64))?;
    encoder.include_checksum(false)?;
    encoder.write_all(raw)?;
    let finished = encoder.finish()?;
    Ok(finished)
}

/// Decodes a `SYNC` v1 zstd bundle with strict header validation and streaming decompression-bomb
/// protection bounded by `max_uncompressed_bytes`.
pub fn decode_sync_bundle(bundle: &[u8], max_uncompressed_bytes: usize) -> Result<Vec<u8>> {
    let header = inspect_sync_header(bundle)?;
    if header.uncompressed_len > max_uncompressed_bytes as u64 {
        return Err(Error::InvalidVpk(format!(
            "SYNC bundle declared uncompressed size {} exceeds {} byte cap",
            header.uncompressed_len, max_uncompressed_bytes
        )));
    }
    let expected_len = usize::try_from(header.uncompressed_len).map_err(|_| {
        Error::InvalidVpk("SYNC bundle declared uncompressed size overflows usize".into())
    })?;

    let payload = &bundle[SYNC_HEADER_SIZE..];
    if payload.len() < ZSTD_FRAME_MAGIC.len() || !payload.starts_with(&ZSTD_FRAME_MAGIC) {
        return Err(Error::InvalidVpk(
            "SYNC bundle payload missing valid zstd frame magic".into(),
        ));
    }

    let mut decoder = zstd::stream::read::Decoder::with_buffer(Cursor::new(payload))
        .map_err(|e| Error::InvalidVpk(format!("SYNC zstd decoder init failed: {e}")))?
        .single_frame();
    decoder
        .window_log_max(MAX_SYNC_ZSTD_WINDOW_LOG)
        .map_err(|e| Error::InvalidVpk(format!("SYNC zstd window_log_max failed: {e}")))?;
    let mut limited = decoder.take((max_uncompressed_bytes as u64).saturating_add(1));

    // Never trust declared uncompressed length for upfront allocation.
    let init_cap = expected_len.min(INITIAL_DECODE_CAPACITY_CAP);
    let mut out = Vec::with_capacity(init_cap);
    let mut chunk = [0u8; STREAM_CHUNK_BYTES];

    loop {
        let n = limited
            .read(&mut chunk)
            .map_err(|e| Error::InvalidVpk(format!("SYNC zstd decode failed: {e}")))?;
        if n == 0 {
            break;
        }
        let next_len = out.len().saturating_add(n);
        if next_len > max_uncompressed_bytes {
            return Err(Error::InvalidVpk(format!(
                "SYNC bundle decompressed output exceeds {max_uncompressed_bytes} byte cap"
            )));
        }
        if next_len > expected_len {
            return Err(Error::InvalidVpk(format!(
                "SYNC bundle decompressed output exceeds declared length {expected_len}"
            )));
        }
        out.extend_from_slice(&chunk[..n]);
    }

    if out.len() != expected_len {
        return Err(Error::InvalidVpk(format!(
            "SYNC bundle decompressed length {} mismatches declared length {expected_len}",
            out.len()
        )));
    }

    // Reject trailing skippable frames, concatenated frames, or trailing garbage after the single frame.
    let cursor = limited.into_inner().finish();
    if cursor.position() != payload.len() as u64 {
        return Err(Error::InvalidVpk(format!(
            "SYNC bundle has {} trailing bytes after Zstd frame",
            (payload.len() as u64).saturating_sub(cursor.position())
        )));
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vpk::{VPK_INLINE_ARCHIVE, VpkDirSpec, build_vpk_v2_dir, crc32};

    #[test]
    fn roundtrips_vpk_deterministically_with_real_compression_savings() {
        // Construct a realistic compressible inline VPK (~512 KiB of patterned texture-like blocks).
        let mut payload = Vec::with_capacity(512 * 1024);
        for i in 0u32..(512 * 1024 / 16) {
            payload.extend_from_slice(&(i % 64).to_le_bytes());
            payload.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD, 0x11, 0x22, 0x33, 0x44]);
            payload.extend_from_slice(&(i / 32).to_le_bytes());
        }
        let vpk_bytes = build_vpk_v2_dir(
            &[VpkDirSpec {
                path: "models/heroes_staging/warden/tex_00.vtex_c".into(),
                crc32: crc32(&payload),
                archive_index: VPK_INLINE_ARCHIVE,
                entry_offset: 0,
                entry_length: payload.len() as u32,
            }],
            &payload,
        )
        .unwrap();

        let encoded_a = encode_sync_zstd(&vpk_bytes).unwrap();
        let encoded_b = encode_sync_zstd(&vpk_bytes).unwrap();
        assert_eq!(encoded_a, encoded_b, "SYNC zstd encoding must be deterministic");
        assert!(is_sync_bundle(&encoded_a));
        assert!(
            encoded_a.len() < vpk_bytes.len() / 2,
            "expected strong compression ratio, raw={} encoded={}",
            vpk_bytes.len(),
            encoded_a.len()
        );

        let hdr = inspect_sync_header(&encoded_a).unwrap();
        assert_eq!(hdr.version, SYNC_BUNDLE_VERSION);
        assert_eq!(hdr.codec, SYNC_CODEC_ZSTD);
        assert_eq!(hdr.flags, 0);
        assert_eq!(hdr.uncompressed_len, vpk_bytes.len() as u64);

        let decoded = decode_sync_bundle(&encoded_a, vpk_bytes.len()).unwrap();
        assert_eq!(decoded, vpk_bytes);
    }

    #[test]
    fn rejects_forged_header_bomb_and_streaming_decompression_bomb() {
        // 1. Forged header claiming 4 GiB uncompressed on a tiny payload -> rejected immediately.
        let sample = encode_sync_zstd(b"hello glamour").unwrap();
        let mut forged_huge_hdr = sample.clone();
        forged_huge_hdr[8..16].copy_from_slice(&(4u64 * 1024 * 1024 * 1024).to_le_bytes());
        let err = decode_sync_bundle(&forged_huge_hdr, 1024 * 1024).unwrap_err();
        assert!(
            err.to_string().contains("exceeds"),
            "unexpected error for forged huge header: {err}"
        );

        // 2. Streaming zstd bomb: real zstd frame decompresses to 4 MiB of zeros (~200 bytes compressed),
        //    with header forged to claim only 4096 bytes uncompressed -> caught by streaming cap!
        let big_zeros = vec![0u8; 4 * 1024 * 1024];
        let mut forged_small_hdr = encode_sync_zstd(&big_zeros).unwrap();
        assert!(forged_small_hdr.len() < 4096);
        forged_small_hdr[8..16].copy_from_slice(&(4096u64).to_le_bytes());
        let err_small = decode_sync_bundle(&forged_small_hdr, 1024 * 1024).unwrap_err();
        assert!(
            err_small.to_string().contains("exceeds"),
            "streaming guard must catch forged small header bomb, got: {err_small}"
        );

        // 3. Honest huge zstd stream against tighter max_uncompressed_bytes cap (512 KiB) -> rejected!
        let mut capped_hdr = encode_sync_zstd(&big_zeros).unwrap();
        capped_hdr[8..16].copy_from_slice(&(512u64 * 1024).to_le_bytes());
        let err_cap = decode_sync_bundle(&capped_hdr, 512 * 1024).unwrap_err();
        assert!(
            err_cap.to_string().contains("cap") || err_cap.to_string().contains("exceeds"),
            "streaming take() cap must catch bomb, got: {err_cap}"
        );
    }

    #[test]
    fn rejects_invalid_magic_version_codec_flags_and_truncation() {
        let valid = encode_sync_zstd(b"glamour test payload bytes 1234567890").unwrap();

        // Short header
        assert!(decode_sync_bundle(&valid[..8], 1024).is_err());

        // Invalid magic
        let mut bad_magic = valid.clone();
        bad_magic[0..4].copy_from_slice(b"NOPE");
        assert!(!is_sync_bundle(&bad_magic));
        assert!(decode_sync_bundle(&bad_magic, 1024).is_err());

        // Unsupported version
        let mut bad_ver = valid.clone();
        bad_ver[4] = 2;
        assert!(decode_sync_bundle(&bad_ver, 1024).is_err());

        // Unsupported codec
        let mut bad_codec = valid.clone();
        bad_codec[5] = 9;
        assert!(decode_sync_bundle(&bad_codec, 1024).is_err());

        // Non-zero flags
        let mut bad_flags = valid.clone();
        bad_flags[6] = 1;
        assert!(decode_sync_bundle(&bad_flags, 1024).is_err());

        // Zero uncompressed_len
        let mut zero_len = valid.clone();
        zero_len[8..16].copy_from_slice(&0u64.to_le_bytes());
        assert!(decode_sync_bundle(&zero_len, 1024).is_err());

        // Non-zstd payload after valid SYNC header
        let mut bad_payload = valid[..SYNC_HEADER_SIZE].to_vec();
        bad_payload.extend_from_slice(b"not-a-zstd-frame-at-all");
        assert!(decode_sync_bundle(&bad_payload, 1024).is_err());

        // Truncated zstd payload
        let trunc = &valid[..valid.len() - 4];
        assert!(decode_sync_bundle(trunc, 1024).is_err());

        // Declared length mismatch (claims larger than actual decoded length)
        let mut mismatch_len = valid.clone();
        mismatch_len[8..16].copy_from_slice(&999u64.to_le_bytes());
        assert!(decode_sync_bundle(&mismatch_len, 2048).is_err());

        // Empty encode rejected
        assert!(encode_sync_zstd(&[]).is_err());
    }
}
