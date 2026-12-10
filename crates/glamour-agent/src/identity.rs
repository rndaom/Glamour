//! Silent per-device Ed25519 identity (zero signup / login wall).
//!
//! Signs `"{timestamp}:{action}:{payload_sha256}"` identically to `server/src/protocol.ts`.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use sha2::{Digest, Sha256};

use crate::{Error, Result};

static KEY_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
pub struct DeviceIdentity {
    signing_key: SigningKey,
    pub device_id: String,
    pub pub_key_hex: String,
}

impl DeviceIdentity {
    pub fn generate() -> Self {
        let signing_key = SigningKey::generate(&mut OsRng);
        Self::from_signing_key(signing_key)
    }

    pub fn from_signing_key(signing_key: SigningKey) -> Self {
        let verifying: VerifyingKey = signing_key.verifying_key();
        let pub_bytes = verifying.to_bytes();
        let pub_key_hex = to_hex(&pub_bytes);
        let device_id = sha256_hex(&pub_bytes);
        Self {
            signing_key,
            device_id,
            pub_key_hex,
        }
    }

    pub fn load_or_create(path: &Path) -> Result<Self> {
        match std::fs::read(path) {
            Ok(raw_bytes) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if let Ok(meta) = std::fs::metadata(path)
                        && (meta.permissions().mode() & 0o077) != 0
                    {
                        let _ = std::fs::set_permissions(
                            path,
                            std::fs::Permissions::from_mode(0o600),
                        );
                    }
                }
                if let Ok(raw) = std::str::from_utf8(&raw_bytes)
                    && let Ok(bytes) = from_hex(raw.trim())
                    && bytes.len() == 32
                {
                    let mut arr = [0u8; 32];
                    arr.copy_from_slice(&bytes);
                    return Ok(Self::from_signing_key(SigningKey::from_bytes(&arr)));
                }
                let fname = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("device.key");
                let bak = path.with_file_name(format!("{fname}.corrupt.bak"));
                let _ = std::fs::rename(path, &bak);
                eprintln!(
                    "[glamour-identity] warning: corrupt key at {}; backed up to {} and generated new identity",
                    path.display(),
                    bak.display()
                );
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                // Propagate transient or permission I/O errors instead of rotating the identity.
                return Err(e.into());
            }
        }
        let id = Self::generate();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let secret_hex = to_hex(&id.signing_key.to_bytes());
        let payload = format!("{secret_hex}\n");

        let seq = KEY_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let fname = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("device.key");
        let tmp_path = path.with_file_name(format!(".{fname}.tmp.{}.{seq}", std::process::id()));

        let write_res = (|| -> std::io::Result<()> {
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&tmp_path)?;
            file.write_all(payload.as_bytes())?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(e.into());
        }
        if let Err(e) = std::fs::rename(&tmp_path, path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(e.into());
        }
        Ok(id)
    }

    /// Signs `"{ts}:{action}:{payload_sha256}"` at the current system timestamp.
    pub fn sign_request(&self, action: &str, payload_sha256: &str) -> (u64, String) {
        self.sign_request_at(unix_now_secs(), action, payload_sha256)
    }

    /// Signs `"{ts}:{action}:{payload_sha256}"` at an explicit Unix timestamp (seconds),
    /// enabling clock-skew compensation against server timestamps.
    pub fn sign_request_at(&self, ts: u64, action: &str, payload_sha256: &str) -> (u64, String) {
        let msg = format!("{ts}:{action}:{payload_sha256}");
        let sig: Signature = self.signing_key.sign(msg.as_bytes());
        (ts, to_hex(&sig.to_bytes()))
    }

    pub fn verify_signature(
        pub_key_hex: &str,
        ts: u64,
        action: &str,
        payload_sha256: &str,
        sig_hex: &str,
    ) -> bool {
        let Ok(pk_bytes) = from_hex(pub_key_hex) else {
            return false;
        };
        let Ok(sig_bytes) = from_hex(sig_hex) else {
            return false;
        };
        if pk_bytes.len() != 32 || sig_bytes.len() != 64 {
            return false;
        }
        let Ok(vk) = VerifyingKey::from_bytes(&pk_bytes.try_into().unwrap()) else {
            return false;
        };
        let sig = Signature::from_bytes(&sig_bytes.try_into().unwrap());
        let msg = format!("{ts}:{action}:{payload_sha256}");
        vk.verify(msg.as_bytes(), &sig).is_ok()
    }
}

pub fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    to_hex(&hasher.finalize())
}

pub fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

pub fn from_hex(hex: &str) -> Result<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return Err(Error::InvalidConfig("odd hex length".into()));
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    let bytes = hex.as_bytes();
    for i in (0..bytes.len()).step_by(2) {
        let hi = hex_nibble(bytes[i])?;
        let lo = hex_nibble(bytes[i + 1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(Error::InvalidConfig(format!("invalid hex byte 0x{b:02x}"))),
    }
}

/// Returns up to `max_chars` Unicode scalar values from `s`, never panicking on multi-byte UTF-8.
pub fn short_prefix(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

/// Generates a random 32-char hex session token for authenticating the local Panorama bridge.
pub fn random_session_token() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    to_hex(&bytes)
}
