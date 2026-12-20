//! Outbound HTTP & WebSocket client talking to `server/` (Cloudflare Workers + Durable Objects + R2)
//! and GameBanana CDN.

#[path = "gb_archive.rs"]
pub mod gb_archive;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::error::Error as StdError;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use futures_util::{SinkExt, StreamExt};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use glamour_vrf::slice_codec::{decode_sync_bundle, encode_sync_zstd};
use glamour_vrf::vpk::MAX_UNTRUSTED_VPK_BYTES;
use thiserror::Error;
use tokio::net::TcpStream;
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::task::JoinSet;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::config::{AudioLayerDescriptor, HeroModDescriptor, PeerStateWire, UiSyncProgress};
use crate::engine::GlamourEngine;
use crate::identity::{sha256_hex, short_prefix, to_hex, unix_now_secs};
use gb_archive::{
    ArchiveLimits, MAX_DIRECT_SLICE_BYTES, MAX_GB_ARCHIVE_BYTES, PayloadFormat,
    detect_payload_format, extract_hero_slice_from_payload,
};

const MAX_DOWNLOAD_REDIRECTS: usize = 3;
/// Single-request `PUT /v1/slices/:sha256` ceiling used by the client (32 MiB); larger slices
/// stream via R2 multipart upload in 8 MiB parts so Cloudflare Worker RAM stays < 24 MiB.
pub const SINGLE_PUT_MAX_BYTES: usize = 32 * 1024 * 1024;
/// Raw slices above 32 MiB are compressed into deterministic `SYNC` v1 zstd bundles when
/// compression saves at least 10%.
pub const ZSTD_COMPRESS_MIN_BYTES: usize = 32 * 1024 * 1024;
/// Part size for chunked R2 multipart uploads (8 MiB: >= 5 MiB R2 min, <= 16 MiB server cap).
pub const MULTIPART_PART_BYTES: usize = 8 * 1024 * 1024;
const TRANSFER_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const TRANSFER_READ_TIMEOUT: Duration = Duration::from_secs(45);
const UPLOAD_TCP_KEEPALIVE: Duration = Duration::from_secs(30);
const UPLOAD_BASE_TIMEOUT_SECS: u64 = 60;
const UPLOAD_MIN_TIMEOUT_SECS: u64 = 90;
const UPLOAD_MAX_TIMEOUT_SECS: u64 = 300;
/// Conservative 1 Mbps (~128 KiB/s) floor used to size per-request upload timeouts so slow home
/// uplinks never suffer spurious mid-body aborts (8 MiB part -> 124s, 32 MiB single PUT -> 300s).
const UPLOAD_CONSERVATIVE_BPS: u64 = 128 * 1024;
const MULTIPART_COMPLETE_MIN_TIMEOUT_SECS: u64 = 90;
const MULTIPART_COMPLETE_MAX_TIMEOUT_SECS: u64 = 180;
const MULTIPART_ABORT_TIMEOUT: Duration = Duration::from_secs(5);
const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// RFC 8305 Happy Eyeballs stagger delay before starting the next address family in parallel so
/// blackholed/flaky IPv6 routes on Windows never stall match WS joins by 3–11+ seconds.
const HAPPY_EYEBALLS_DELAY: Duration = Duration::from_millis(250);
const WS_LEAVE_TIMEOUT: Duration = Duration::from_millis(350);
const WS_PING_INTERVAL: Duration = Duration::from_secs(20);
const WS_PONG_TIMEOUT: Duration = Duration::from_secs(15);
const WS_JOIN_URGENT_MIN_INTERVAL: Duration = Duration::from_millis(400);
const WS_JOIN_DEBOUNCE_IDLE: Duration = Duration::from_millis(900);
const WS_JOIN_BATCH_INTERVAL: Duration = Duration::from_millis(3000);
const WS_JOIN_FLUSH_CHECK_INTERVAL: Duration = Duration::from_millis(300);
const UPLOAD_MAX_ATTEMPTS: usize = 3;
const FETCH_MAX_ATTEMPTS: usize = 3;
const MAX_CONCURRENT_PEER_DOWNLOADS: usize = 3;
const MAX_CONCURRENT_BATCH_RESOLVES: usize = 4;
const MAX_CONCURRENT_UPLOADS: usize = 2;
const MAX_CONCURRENT_HEAVY_UPLOADS: usize = 1;
const MAX_CLOCK_OFFSET_SECS: i64 = 5 * 365 * 86400;

/// Computes a size-aware request timeout for a single HTTP slice or multipart-part upload.
///
/// Unlike `reqwest::ClientBuilder::read_timeout` (which in `reqwest` 0.12 starts a fixed
/// non-resetting sleep on `.send()` before the upload body finishes transmitting), this budget
/// scales with payload size against a conservative ~1 Mbps floor plus 60s of TLS/Worker/R2
/// processing headroom, clamped to `90s..=300s`.
pub fn upload_request_timeout(byte_len: usize) -> Duration {
    let transfer_secs = (byte_len as u64).div_ceil(UPLOAD_CONSERVATIVE_BPS);
    let secs = UPLOAD_BASE_TIMEOUT_SECS
        .saturating_add(transfer_secs)
        .clamp(UPLOAD_MIN_TIMEOUT_SECS, UPLOAD_MAX_TIMEOUT_SECS);
    Duration::from_secs(secs)
}

/// Computes the timeout for `POST /v1/slices/:sha256/multipart/:id/complete`, which assembles
/// up to 160 MiB in R2, streams SHA-256 verification, and copies staging -> live.
pub fn multipart_complete_timeout(total_bytes: usize) -> Duration {
    let verify_secs = (total_bytes as u64).div_ceil(2 * 1024 * 1024);
    let secs = MULTIPART_COMPLETE_MIN_TIMEOUT_SECS
        .saturating_add(verify_secs)
        .clamp(
            MULTIPART_COMPLETE_MIN_TIMEOUT_SECS,
            MULTIPART_COMPLETE_MAX_TIMEOUT_SECS,
        );
    Duration::from_secs(secs)
}

static DERIVED_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Sanitizes an arbitrary mod display name to a valid HTTP header value (`0x20..=0x7E`),
/// falling back to `"Mod"` if no printable ASCII characters remain (AGT-H5).
pub fn sanitize_header_ascii(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(64));
    let mut prev_space = true;
    for b in raw.bytes() {
        if (0x20..=0x7E).contains(&b) {
            let ch = b as char;
            if ch == ' ' {
                if !prev_space && out.len() < 64 {
                    out.push(' ');
                    prev_space = true;
                }
            } else if out.len() < 64 {
                out.push(ch);
                prev_space = false;
            }
        }
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        "Mod".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Parses an RFC 7231 IMF-fixdate HTTP `Date` header (e.g. `"Sun, 06 Nov 1994 08:49:37 GMT"`)
/// into Unix epoch seconds for fallback clock-skew compensation.
pub fn parse_http_date_secs(raw: &str) -> Option<i64> {
    let parts: Vec<&str> = raw.split_whitespace().collect();
    if parts.len() < 5 {
        return None;
    }
    let day: i64 = parts[1].parse().ok()?;
    let month: i64 = match parts[2] {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: i64 = parts[3].parse().ok()?;
    let mut hms = parts[4].split(':');
    let hour: i64 = hms.next()?.parse().ok()?;
    let min: i64 = hms.next()?.parse().ok()?;
    let sec: i64 = hms.next()?.parse().ok()?;
    if !(1..=31).contains(&day)
        || !(1970..=2200).contains(&year)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=60).contains(&sec)
    {
        return None;
    }
    // Howard Hinnant's civil-to-days algorithm from 1970-01-01.
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m_adj = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * m_adj + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3_600 + min * 60 + sec)
}

fn is_retryable_http_status(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status == reqwest::StatusCode::REQUEST_TIMEOUT
        || status.is_server_error()
}

fn retry_backoff_duration(attempt_idx: usize, headers: Option<&reqwest::header::HeaderMap>) -> Duration {
    if let Some(hdrs) = headers
        && let Some(raw) = hdrs.get("retry-after").and_then(|v| v.to_str().ok())
        && let Ok(secs) = raw.trim().parse::<u64>()
    {
        // The Worker's fixed window lasts up to a minute. Shortening Retry-After
        // can exhaust all three upload attempts before that window resets.
        return Duration::from_secs(secs.clamp(1, 60));
    }
    match attempt_idx {
        0 => Duration::from_millis(250),
        1 => Duration::from_millis(750),
        _ => Duration::from_millis(1500),
    }
}

struct InFlightKeyGuard<T: Eq + std::hash::Hash> {
    set: Arc<Mutex<HashSet<T>>>,
    key: Option<T>,
}

impl<T: Eq + std::hash::Hash> Drop for InFlightKeyGuard<T> {
    fn drop(&mut self) {
        if let Some(k) = self.key.take() {
            let mut g = self.set.lock().unwrap_or_else(|e| e.into_inner());
            g.remove(&k);
        }
    }
}

struct MatchCancelOnDrop {
    tx: watch::Sender<bool>,
    active_match_cancel: Arc<Mutex<ActiveMatchCancelState>>,
    match_epoch: u64,
}

impl Drop for MatchCancelOnDrop {
    fn drop(&mut self) {
        let _ = self.tx.send(true);
        let mut g = self
            .active_match_cancel
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if g.as_ref().is_some_and(|(ep, _)| *ep == self.match_epoch) {
            *g = None;
        }
    }
}

/// Returns true iff `value` is a canonical 64-character lowercase hexadecimal SHA-256 string.
pub fn is_valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn normalize_sha256(raw: &str) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    if is_valid_sha256(&lower) {
        Some(lower)
    } else {
        None
    }
}

fn is_valid_gb_dl_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/dl/") else {
        return false;
    };
    let id = rest.strip_suffix('/').unwrap_or(rest);
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

fn matches_loopback_gb_mirror(url: &Url, mirrors: &[Url]) -> bool {
    mirrors.iter().any(|mirror| same_origin(url, mirror))
}

fn is_gamebanana_origin(url: &Url, mirrors: &[Url]) -> bool {
    if matches_loopback_gb_mirror(url, mirrors) {
        return true;
    }
    matches!(
        url.host_str().map(str::to_ascii_lowercase).as_deref(),
        Some("files.gamebanana.com" | "gamebanana.com")
    )
}

/// Validates that an untrusted peer mod download URL (or any redirect target) strictly
/// points either to:
/// 1. The user's configured Glamour server `/v1/slices/<64-hex>` endpoint, OR
/// 2. Official GameBanana HTTPS CDN (`https://files.gamebanana.com/...` or `https://gamebanana.com/dl/<id>`).
///
/// Blocks third-party IP grabbers, arbitrary HTTP links, credentialed URLs, and localhost/LAN SSRF.
pub fn validate_download_url(raw_url: &str, configured_server_url: &str) -> Result<Url, String> {
    validate_download_url_with_mirrors(raw_url, configured_server_url, &[])
}

fn validate_download_url_with_mirrors(
    raw_url: &str,
    configured_server_url: &str,
    loopback_gb_mirrors: &[Url],
) -> Result<Url, String> {
    let url = Url::parse(raw_url).map_err(|e| format!("invalid download URL: {e}"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("download URL must not embed credentials".into());
    }

    // 1. Check exact origin match against the user's configured sync server (`/v1/slices/<sha256>`).
    if let Ok(server) = Url::parse(configured_server_url)
        && same_origin(&url, &server)
    {
        if let Some(sha) = url.path().strip_prefix("/v1/slices/")
            && is_valid_sha256(sha)
            && url.query().is_none()
        {
            return Ok(url);
        }
        return Err("sync-server download URL path must be /v1/slices/<64-hex>".into());
    }

    // 2. Local loopback mock GameBanana mirror origins (strictly loopback-only, empty in production).
    if !loopback_gb_mirrors.is_empty() && matches_loopback_gb_mirror(&url, loopback_gb_mirrors) {
        if url.path().starts_with("/dl/") {
            if is_valid_gb_dl_path(url.path()) {
                return Ok(url);
            }
            return Err("disallowed gamebanana.com path (expected /dl/<id>)".into());
        }
        if url.path().len() > 1 {
            return Ok(url);
        }
        return Err("disallowed empty GameBanana download path".into());
    }

    // 3. Otherwise require strict HTTPS GameBanana CDN hosts (no private IPs, no arbitrary hosts).
    if url.scheme() != "https" {
        return Err(format!("disallowed non-HTTPS download scheme '{}'", url.scheme()));
    }
    if url.port().is_some_and(|p| p != 443) {
        return Err("disallowed non-443 port on external download URL".into());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "download URL missing host".to_string())?
        .to_ascii_lowercase();
    if host == "files.gamebanana.com" {
        if url.path().len() > 1 {
            return Ok(url);
        }
        return Err("disallowed empty GameBanana CDN path".into());
    }
    if host == "gamebanana.com" {
        if is_valid_gb_dl_path(url.path()) {
            return Ok(url);
        }
        return Err("disallowed gamebanana.com path (expected /dl/<id>)".into());
    }
    Err(format!("disallowed download host '{host}'"))
}

fn format_reqwest_error(err: &reqwest::Error) -> String {
    let mut parts = vec![err.to_string()];
    let mut cur: Option<&(dyn StdError + 'static)> = err.source();
    while let Some(src) = cur {
        parts.push(src.to_string());
        cur = src.source();
    }
    parts.join(": ")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FetchStage {
    Primary,
    AudioLayer,
    Both,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerFetchSource {
    LocalCache,
    LocalDerivedCache,
    DirectR2,
    GameBananaDirectVpk,
    GameBananaZip,
    R2FallbackAfterGameBanana,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerFetchOutcome {
    pub source: PeerFetchSource,
    pub applied_sha256: String,
    pub archive_entry: Option<String>,
}

#[derive(Debug, Error)]
pub enum PeerDownloadError {
    #[error("invalid slice SHA-256 '{0}'")]
    InvalidHash(String),
    #[error("unsafe download URL: {0}")]
    UnsafeUrl(String),
    #[error("blocked HTTP redirect: {0}")]
    BlockedRedirect(String),
    #[error("unsafe archive rejected: {0}")]
    UnsafeArchive(String),
    #[error("payload exceeded size cap")]
    Oversized,
    #[error("corrupt VPK payload: {0}")]
    CorruptVpk(String),
    #[error("SHA-256 hash mismatch")]
    HashMismatch,
    #[error("engine rejected peer mod (safety or corrupt VPK)")]
    EngineRejected,
    #[error("peer mod download unavailable: {0}")]
    Unavailable(String),
}

#[derive(Debug)]
enum DownloadFailure {
    UnsafeUrl(String),
    BlockedRedirect(String),
    Oversized,
    HttpStatus(u16),
    Transport(String),
}

impl DownloadFailure {
    fn to_legacy_string(&self) -> String {
        match self {
            Self::UnsafeUrl(msg) => msg.clone(),
            Self::BlockedRedirect(msg) => format!("blocked redirect: {msg}"),
            Self::Oversized => "Blocked: Oversized".into(),
            Self::HttpStatus(code) => format!("HTTP status {code}"),
            Self::Transport(msg) => format!("download failed: {msg}"),
        }
    }
}

#[derive(Debug)]
enum PrimaryGbFailure {
    Oversized,
    HashMismatch,
    Unavailable(String),
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResolveHashResp {
    found: bool,
    entry: Option<ModIndexEntry>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ModFlagCounts {
    pub nsfw: u32,
    pub broken: u32,
    pub cheat: u32,
}

impl ModFlagCounts {
    pub fn total(&self) -> u32 {
        self.nsfw
            .saturating_add(self.broken)
            .saturating_add(self.cheat)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModIndexEntry {
    pub source: String,
    pub gb_mod_id: Option<u64>,
    pub gb_file_id: Option<u64>,
    pub download_url: Option<String>,
    pub nsfw: bool,
    pub verified_sfw: bool,
    #[serde(default)]
    pub blocked: bool,
    #[serde(default)]
    pub flag_counts: Option<ModFlagCounts>,
    #[serde(default)]
    pub report_count: Option<u32>,
}

impl ModIndexEntry {
    pub fn effective_report_count(&self) -> Option<u32> {
        self.report_count
            .or_else(|| self.flag_counts.as_ref().map(ModFlagCounts::total))
            .filter(|&count| count > 0)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UploadSliceResp {
    #[serde(default)]
    entry: Option<ModIndexEntry>,
}

enum ResolveHashOutcome {
    Found(ModIndexEntry),
    Blocked,
    Cancelled,
    NotFound,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ServerRoomMsg {
    RoomState {
        #[serde(rename = "matchId")]
        _match_id: String,
        peers: Vec<PeerStateWire>,
    },
    Pong,
    Error {
        message: String,
    },
}

fn encode_path_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{byte:02X}");
        }
    }
    out
}

/// Prepares a canonical single-hero VPK slice for R2 wire transfer.
///
/// Slices `<= ZSTD_COMPRESS_MIN_BYTES` (32 MiB) stay raw VPK bytes for backwards compatibility
/// and zero CPU overhead. Slices `> 32 MiB` are encoded as deterministic `SYNC` v1 zstd bundles
/// whenever zstd saves at least 10%.
pub fn prepare_wire_slice(vpk_bytes: Vec<u8>, vpk_sha: String) -> (Vec<u8>, String, bool) {
    if vpk_bytes.len() <= ZSTD_COMPRESS_MIN_BYTES {
        return (vpk_bytes, vpk_sha, false);
    }
    if let Ok(compressed) = encode_sync_zstd(&vpk_bytes)
        && compressed.len().saturating_mul(10) <= vpk_bytes.len().saturating_mul(9)
    {
        let wire_sha = sha256_hex(&compressed);
        return (compressed, wire_sha, true);
    }
    (vpk_bytes, vpk_sha, false)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MultipartInitResp {
    #[serde(default)]
    deduplicated: bool,
    upload_id: Option<String>,
    #[serde(default)]
    entry: Option<ModIndexEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MultipartPartResp {
    part_number: usize,
    etag: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct MultipartCompletePart {
    part_number: usize,
    etag: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeroSyncOutcome {
    Published,
    AlreadyInFlight,
    Blocked,
    SkippedTooBig,
    Cancelled,
    RateLimited,
    Failed,
}

impl HeroSyncOutcome {
    fn with_audio_fallback(self, fallback: Self) -> Self {
        match fallback {
            Self::Published | Self::Cancelled => fallback,
            _ => self,
        }
    }
}

// A cache miss can also mean a transient read error. Confirm a bad digest before eviction.
fn evict_if_corrupt(path: &std::path::Path, sha: &str) {
    use std::io::Read;
    let Ok(file) = std::fs::File::open(path) else { return };
    let mut digest = Sha256::new();
    if std::io::copy(&mut file.take(MAX_UNTRUSTED_VPK_BYTES as u64 + 1), &mut digest).is_ok()
        && to_hex(&digest.finalize()) != sha
    {
        let _ = std::fs::remove_file(path);
    }
}

enum UploadAttemptOutcome {
    Uploaded(Option<ModIndexEntry>),
    Cancelled,
    RateLimited,
    Failed,
}

enum AudioLayerPublishOutcome {
    Published(AudioLayerDescriptor),
    Blocked,
    SkippedTooBig,
    Cancelled,
    RateLimited,
    Failed,
}

impl HeroSyncOutcome {
    fn failure_message(self) -> Option<&'static str> {
        match self {
            Self::RateLimited => Some("Upload rate limited. Retry later."),
            Self::SkippedTooBig => Some("Layer exceeds 160 MiB."),
            Self::Blocked => Some("Blocked by the server."),
            Self::Failed => Some("Upload failed. Retry sync."),
            _ => None,
        }
    }
}

struct InFlightHeroUpload {
    token: u64,
    base_url: String,
    slice_key: String,
    cancel_tx: watch::Sender<bool>,
}

struct HeroUploadGuard {
    map: Arc<Mutex<HashMap<String, InFlightHeroUpload>>>,
    hero_slug: String,
    token: u64,
}

impl Drop for HeroUploadGuard {
    fn drop(&mut self) {
        let mut g = self.map.lock().unwrap_or_else(|e| e.into_inner());
        if g.get(&self.hero_slug)
            .is_some_and(|entry| entry.token == self.token)
        {
            g.remove(&self.hero_slug);
        }
    }
}

async fn wait_cancelled(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
}

fn is_cancelled_opt(rx: Option<&watch::Receiver<bool>>) -> bool {
    rx.is_some_and(|r| *r.borrow())
}

async fn wait_cancelled_opt(rx: Option<&mut watch::Receiver<bool>>) {
    match rx {
        Some(r) => wait_cancelled(r).await,
        None => std::future::pending::<()>().await,
    }
}

async fn sleep_or_cancel(delay: Duration, cancel_rx: Option<&mut watch::Receiver<bool>>) -> bool {
    tokio::select! {
        biased;
        _ = wait_cancelled_opt(cancel_rx) => true,
        _ = tokio::time::sleep(delay) => false,
    }
}

fn sig_from_mods(mods: &BTreeMap<String, HeroModDescriptor>) -> Vec<(String, String)> {
    mods.iter()
        .map(|(slug, d)| {
            let key = match &d.audio_layer {
                Some(al) => format!("{}+{}", d.slice_sha256, al.slice_sha256),
                None => d.slice_sha256.clone(),
            };
            (slug.clone(), key)
        })
        .collect()
}

fn confirmed_hero_sha(local_hero: Option<&str>, sig: &[(String, String)]) -> Option<String> {
    let slug = local_hero?;
    sig.iter()
        .find(|(s, _)| s == slug)
        .map(|(_, sha)| sha.clone())
}

/// Decides whether a pending match-room `join` loadout update should be sent now.
///
/// - First skin published or confirmed hero's slice changed -> flush immediately once the
///   400ms safety floor has elapsed so teammates receive our active skin without waiting for
///   background multi-hero uploads.
/// - Idle (`batch_sync_depth == 0`) -> flush once `WS_JOIN_DEBOUNCE_IDLE` (900ms) has elapsed
///   so single-mod tweaks coalesce cleanly and completed batches flush promptly.
/// - Bulk batch sync active (`batch_sync_depth > 0`) -> throttle non-urgent progress updates to
///   at most once per `WS_JOIN_BATCH_INTERVAL` (3000ms) to avoid tripping the server's WS rate
///   limit when enabling large multi-hero packs.
fn should_flush_join_update(
    elapsed_since_last_join: Duration,
    batch_sync_depth: usize,
    urgent: bool,
) -> bool {
    if urgent {
        elapsed_since_last_join >= WS_JOIN_URGENT_MIN_INTERVAL
    } else if batch_sync_depth == 0 {
        elapsed_since_last_join >= WS_JOIN_DEBOUNCE_IDLE
    } else {
        elapsed_since_last_join >= WS_JOIN_BATCH_INTERVAL
    }
}

struct SyncProgressGuard {
    engine: Arc<GlamourEngine>,
    batch_depth: Arc<AtomicUsize>,
    single_depth: Arc<AtomicUsize>,
    batch_done_tx: Arc<watch::Sender<u64>>,
    is_batch: bool,
    counted: bool,
}

impl Drop for SyncProgressGuard {
    fn drop(&mut self) {
        if !self.counted {
            return;
        }
        if self.is_batch {
            let prev = self.batch_depth.fetch_sub(1, Ordering::SeqCst);
            if prev == 1 {
                self.batch_done_tx.send_modify(|n| *n = n.wrapping_add(1));
            }
        } else {
            self.single_depth.fetch_sub(1, Ordering::SeqCst);
        }
        if self.batch_depth.load(Ordering::SeqCst) == 0
            && self.single_depth.load(Ordering::SeqCst) == 0
        {
            self.engine.set_sync_progress(None);
        }
    }
}

struct PrefetchKeyGuard {
    set: Arc<Mutex<HashSet<String>>>,
    key: String,
}

impl Drop for PrefetchKeyGuard {
    fn drop(&mut self) {
        let mut g = self.set.lock().unwrap_or_else(|e| e.into_inner());
        g.remove(&self.key);
    }
}

/// Interleaves IPv6 and IPv4 socket addresses per RFC 8305 §4 (starting with the first family
/// returned by DNS) so neither family monopolizes connection attempts.
pub(crate) fn interleave_addrs_rfc8305(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let mut v6 = VecDeque::new();
    let mut v4 = VecDeque::new();
    let mut seen = HashSet::with_capacity(addrs.len());
    let first_is_v6 = addrs.first().is_some_and(SocketAddr::is_ipv6);
    for a in addrs {
        if !seen.insert(a) {
            continue;
        }
        if a.is_ipv6() {
            v6.push_back(a);
        } else {
            v4.push_back(a);
        }
    }
    let mut out = Vec::with_capacity(v6.len() + v4.len());
    let mut take_v6 = first_is_v6;
    while !v6.is_empty() || !v4.is_empty() {
        if take_v6 {
            if let Some(a) = v6.pop_front() {
                out.push(a);
            } else if let Some(a) = v4.pop_front() {
                out.push(a);
            }
        } else if let Some(a) = v4.pop_front() {
            out.push(a);
        } else if let Some(a) = v6.pop_front() {
            out.push(a);
        }
        take_v6 = !take_v6;
    }
    out
}

/// RFC 8305 Happy Eyeballs parallel IPv4+IPv6 TCP connector.
///
/// Races interleaved candidate addresses staggered by `attempt_delay`, advancing immediately when
/// an attempt fails fast, and cancels all remaining pending attempts as soon as the first TCP
/// handshake succeeds.
pub(crate) async fn connect_tcp_happy_eyeballs(
    addrs: Vec<SocketAddr>,
    attempt_delay: Duration,
) -> std::io::Result<TcpStream> {
    let ordered = interleave_addrs_rfc8305(addrs);
    if ordered.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AddrNotAvailable,
            "no socket addresses resolved",
        ));
    }

    let mut pending = ordered.into_iter();
    let mut attempts: JoinSet<std::io::Result<TcpStream>> = JoinSet::new();
    let mut last_err: Option<std::io::Error> = None;

    if let Some(first) = pending.next() {
        attempts.spawn(async move { TcpStream::connect(first).await });
    }

    loop {
        if let Some(next_addr) = pending.next() {
            let sleep = tokio::time::sleep(attempt_delay);
            tokio::pin!(sleep);
            tokio::select! {
                biased;
                joined = attempts.join_next(), if !attempts.is_empty() => {
                    match joined {
                        Some(Ok(Ok(stream))) => {
                            let _ = stream.set_nodelay(true);
                            attempts.abort_all();
                            return Ok(stream);
                        }
                        Some(Ok(Err(e))) => {
                            last_err = Some(e);
                            // RFC 8305 §5: on fast failure, immediately try the next address.
                            attempts.spawn(async move { TcpStream::connect(next_addr).await });
                        }
                        Some(Err(_)) | None => {
                            attempts.spawn(async move { TcpStream::connect(next_addr).await });
                        }
                    }
                }
                _ = &mut sleep => {
                    attempts.spawn(async move { TcpStream::connect(next_addr).await });
                }
            }
        } else {
            match attempts.join_next().await {
                Some(Ok(Ok(stream))) => {
                    let _ = stream.set_nodelay(true);
                    attempts.abort_all();
                    return Ok(stream);
                }
                Some(Ok(Err(e))) => {
                    last_err = Some(e);
                }
                Some(Err(_)) => {}
                None => {
                    return Err(last_err.unwrap_or_else(|| {
                        std::io::Error::new(
                            std::io::ErrorKind::NotConnected,
                            "all Happy Eyeballs TCP connect attempts failed",
                        )
                    }));
                }
            }
        }
    }
}

async fn connect_ws_happy_eyeballs(
    ws_url: &str,
) -> Result<
    (
        WebSocketStream<MaybeTlsStream<TcpStream>>,
        tokio_tungstenite::tungstenite::handshake::client::Response,
    ),
    tokio_tungstenite::tungstenite::Error,
> {
    let parsed = Url::parse(ws_url).map_err(|e| {
        tokio_tungstenite::tungstenite::Error::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("invalid WS URL: {e}"),
        ))
    })?;
    let port = parsed.port_or_known_default().ok_or_else(|| {
        tokio_tungstenite::tungstenite::Error::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "missing port for WS URL",
        ))
    })?;
    let raw_host = parsed.host_str().ok_or_else(|| {
        tokio_tungstenite::tungstenite::Error::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "missing host in WS URL",
        ))
    })?;
    let host_unbracketed = raw_host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(raw_host);
    let addrs: Vec<SocketAddr> = if let Ok(ip) = host_unbracketed.parse::<IpAddr>() {
        vec![SocketAddr::new(ip, port)]
    } else {
        tokio::net::lookup_host((host_unbracketed, port))
            .await
            .map_err(tokio_tungstenite::tungstenite::Error::Io)?
            .collect()
    };
    let stream = connect_tcp_happy_eyeballs(addrs, HAPPY_EYEBALLS_DELAY)
        .await
        .map_err(tokio_tungstenite::tungstenite::Error::Io)?;
    tokio_tungstenite::client_async_tls_with_config(ws_url, stream, None, None).await
}

type InFlightDownloadKey = (u64, String, String, Option<String>);
type ActiveMatchCancelState = Option<(u64, watch::Receiver<bool>)>;

#[derive(Clone)]
pub struct SyncClient {
    http: reqwest::Client,
    transfer_http: reqwest::Client,
    upload_http: reqwest::Client,
    engine: Arc<GlamourEngine>,
    loopback_gb_mirrors: Arc<Vec<Url>>,
    batch_sync_depth: Arc<AtomicUsize>,
    batch_sync_done_tx: Arc<watch::Sender<u64>>,
    batch_sync_gen: Arc<AtomicU64>,
    batch_cancel: Arc<Mutex<Option<watch::Sender<bool>>>>,
    single_sync_depth: Arc<AtomicUsize>,
    single_sync_gen: Arc<AtomicU64>,
    clock_offset_secs: Arc<AtomicI64>,
    upload_seq: Arc<AtomicU64>,
    hero_uploads: Arc<Mutex<HashMap<String, InFlightHeroUpload>>>,
    upload_sem: Arc<Semaphore>,
    heavy_upload_sem: Arc<Semaphore>,
    in_flight_downloads: Arc<Mutex<HashSet<InFlightDownloadKey>>>,
    prefetch_inflight: Arc<Mutex<HashSet<String>>>,
    download_sem: Arc<Semaphore>,
    active_match_cancel: Arc<Mutex<ActiveMatchCancelState>>,
}

impl SyncClient {
    pub fn new(engine: Arc<GlamourEngine>) -> Self {
        Self::build(engine, Vec::new())
    }

    pub fn clock_offset_secs(&self) -> i64 {
        self.clock_offset_secs.load(Ordering::Acquire)
    }

    pub fn set_clock_offset_secs(&self, offset_secs: i64) {
        self.clock_offset_secs.store(
            offset_secs.clamp(-MAX_CLOCK_OFFSET_SECS, MAX_CLOCK_OFFSET_SECS),
            Ordering::Release,
        );
    }

    fn current_auth_ts(&self) -> u64 {
        let local = unix_now_secs() as i64;
        let offset = self.clock_offset_secs.load(Ordering::Acquire);
        local.saturating_add(offset).max(1) as u64
    }

    fn sign_request(&self, action: &str, payload_sha256: &str) -> (u64, String) {
        self.engine
            .identity
            .sign_request_at(self.current_auth_ts(), action, payload_sha256)
    }

    fn sign_request_with_offset(&self, action: &str, payload_sha256: &str) -> (u64, String, i64) {
        let local = unix_now_secs() as i64;
        let offset = self.clock_offset_secs.load(Ordering::Acquire);
        let ts = local.saturating_add(offset).max(1) as u64;
        let (signed_ts, sig) = self
            .engine
            .identity
            .sign_request_at(ts, action, payload_sha256);
        (signed_ts, sig, offset)
    }

    /// Inspects `X-Glamour-Server-Time` (preferred) or HTTP `Date` headers on 401 auth errors
    /// to learn clock skew on drifted dual-boot / RTC-desynced PCs (SRV-M6).
    /// Returns `true` when the learned offset differs from `request_offset_secs` (the offset
    /// used to sign the failing request) so concurrent 401 requests all retry once instead of
    /// racing on the shared atomic.
    fn maybe_learn_clock_offset(
        &self,
        headers: &reqwest::header::HeaderMap,
        request_offset_secs: i64,
    ) -> bool {
        let server_ts = headers
            .get("x-glamour-server-time")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<i64>().ok())
            .or_else(|| {
                headers
                    .get(reqwest::header::DATE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_http_date_secs)
            });
        let Some(srv_ts) = server_ts else {
            return false;
        };
        if srv_ts <= 0 {
            return false;
        }
        let local_ts = unix_now_secs() as i64;
        let offset = srv_ts.saturating_sub(local_ts);
        if offset.abs() > MAX_CLOCK_OFFSET_SECS {
            return false;
        }
        let prev = self.clock_offset_secs.swap(offset, Ordering::AcqRel);
        if (offset - prev).abs() >= 2 {
            eprintln!(
                "[glamour-sync] learned server clock skew offset={offset}s (prev={prev}s)"
            );
        }
        (offset - request_offset_secs).abs() >= 2
    }

    /// Constructs a `SyncClient` allowing additional strictly loopback (`127.0.0.1`/`localhost`/`[::1]`)
    /// origins to act as mock GameBanana download/CDN servers during offline integration tests.
    pub fn with_loopback_gb_mirrors(
        engine: Arc<GlamourEngine>,
        mirror_origins: &[&str],
    ) -> Result<Self, String> {
        let mut parsed = Vec::with_capacity(mirror_origins.len());
        for raw in mirror_origins {
            let url = Url::parse(raw).map_err(|e| format!("invalid mirror origin '{raw}': {e}"))?;
            if url.scheme() != "http" && url.scheme() != "https" {
                return Err(format!("mirror origin must be http/https: '{raw}'"));
            }
            if !url.username().is_empty() || url.password().is_some() {
                return Err(format!("mirror origin must not embed credentials: '{raw}'"));
            }
            let host = url
                .host_str()
                .ok_or_else(|| format!("mirror origin missing host: '{raw}'"))?
                .to_ascii_lowercase();
            if !is_loopback_host(&host) {
                return Err(format!("mirror origin host '{host}' must be loopback"));
            }
            parsed.push(url);
        }
        Ok(Self::build(engine, parsed))
    }

    fn build_redirect_policy(
        engine: Arc<GlamourEngine>,
        mirrors: Arc<Vec<Url>>,
    ) -> reqwest::redirect::Policy {
        reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= MAX_DOWNLOAD_REDIRECTS {
                return attempt.error("blocked redirect: too many redirects");
            }
            let server_url = engine.effective_server_url();
            let started_on_gb = attempt
                .previous()
                .first()
                .is_some_and(|first| is_gamebanana_origin(first, &mirrors));
            match validate_download_url_with_mirrors(
                attempt.url().as_str(),
                &server_url,
                &mirrors,
            ) {
                Ok(validated) => {
                    if started_on_gb && !is_gamebanana_origin(&validated, &mirrors) {
                        attempt.error(
                            "blocked redirect: GameBanana download cannot redirect to non-GameBanana origin",
                        )
                    } else {
                        attempt.follow()
                    }
                }
                Err(reason) => attempt.error(format!("blocked redirect: {reason}")),
            }
        })
    }

    fn build(engine: Arc<GlamourEngine>, mirrors: Vec<Url>) -> Self {
        let mirrors_arc = Arc::new(mirrors);
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("Glamour/0.1")
            .build()
            .expect("reqwest rpc client");
        // Downloads use connect + per-chunk idle read timeout (NO fixed 90s wall cap)
        // so slow but steady 160 MiB downloads never abort mid-stream (AGT-H5).
        let transfer_http = reqwest::Client::builder()
            .connect_timeout(TRANSFER_CONNECT_TIMEOUT)
            .read_timeout(TRANSFER_READ_TIMEOUT)
            .redirect(Self::build_redirect_policy(
                Arc::clone(&engine),
                Arc::clone(&mirrors_arc),
            ))
            .user_agent("Glamour/0.1")
            .build()
            .expect("reqwest transfer client");
        // Uploads MUST NOT set `reqwest::ClientBuilder::read_timeout` because in reqwest 0.12
        // `read_timeout` starts a fixed non-resetting sleep on `.send()` before the request body
        // finishes transmitting (killing 8-32 MiB uploads mid-body at 45s on home uplinks).
        // Each upload request sets an explicit size-aware `.timeout(upload_request_timeout(...))`.
        let upload_http = reqwest::Client::builder()
            .connect_timeout(TRANSFER_CONNECT_TIMEOUT)
            .tcp_keepalive(UPLOAD_TCP_KEEPALIVE)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("Glamour/0.1")
            .build()
            .expect("reqwest upload client");
        let (batch_sync_done_tx, _) = watch::channel(0u64);
        Self {
            http,
            transfer_http,
            upload_http,
            engine,
            loopback_gb_mirrors: mirrors_arc,
            batch_sync_depth: Arc::new(AtomicUsize::new(0)),
            batch_sync_done_tx: Arc::new(batch_sync_done_tx),
            batch_sync_gen: Arc::new(AtomicU64::new(0)),
            batch_cancel: Arc::new(Mutex::new(None)),
            single_sync_depth: Arc::new(AtomicUsize::new(0)),
            single_sync_gen: Arc::new(AtomicU64::new(0)),
            clock_offset_secs: Arc::new(AtomicI64::new(0)),
            upload_seq: Arc::new(AtomicU64::new(1)),
            hero_uploads: Arc::new(Mutex::new(HashMap::new())),
            upload_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_UPLOADS)),
            heavy_upload_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_HEAVY_UPLOADS)),
            in_flight_downloads: Arc::new(Mutex::new(HashSet::new())),
            prefetch_inflight: Arc::new(Mutex::new(HashSet::new())),
            download_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_PEER_DOWNLOADS)),
            active_match_cancel: Arc::new(Mutex::new(None)),
        }
    }

    fn is_gamebanana_url(&self, url: &Url) -> bool {
        is_gamebanana_origin(url, &self.loopback_gb_mirrors)
    }

    fn register_hero_upload(
        &self,
        hero_slug: &str,
        base_url: &str,
        slice_key: &str,
    ) -> Option<(HeroUploadGuard, watch::Receiver<bool>)> {
        let mut g = self
            .hero_uploads
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = g.get(hero_slug) {
            if existing.slice_key == slice_key && existing.base_url == base_url {
                return None;
            }
            let _ = existing.cancel_tx.send(true);
        }
        let token = self.upload_seq.fetch_add(1, Ordering::Relaxed);
        let (cancel_tx, cancel_rx) = watch::channel(false);
        g.insert(
            hero_slug.to_string(),
            InFlightHeroUpload {
                token,
                base_url: base_url.to_string(),
                slice_key: slice_key.to_string(),
                cancel_tx,
            },
        );
        Some((
            HeroUploadGuard {
                map: Arc::clone(&self.hero_uploads),
                hero_slug: hero_slug.to_string(),
                token,
            },
            cancel_rx,
        ))
    }

    fn cancel_hero_upload(&self, hero_slug: &str) {
        let mut g = self
            .hero_uploads
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = g.remove(hero_slug) {
            let _ = existing.cancel_tx.send(true);
        }
    }

    fn cancel_stale_hero_uploads(
        &self,
        base_url: &str,
        active_loadouts: &BTreeMap<String, crate::engine::ActiveLocalHeroLoadout>,
    ) {
        let mut g = self
            .hero_uploads
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let stale: Vec<String> = g
            .iter()
            .filter(|(slug, entry)| {
                entry.base_url != base_url
                    || active_loadouts
                        .get(*slug)
                        .and_then(|l| l.slice_key())
                        .as_deref()
                        != Some(entry.slice_key.as_str())
            })
            .map(|(slug, _)| slug.clone())
            .collect();
        for slug in stale {
            if let Some(entry) = g.remove(&slug) {
                let _ = entry.cancel_tx.send(true);
            }
        }
    }

    fn is_loadout_still_active(&self, slug: &str, slice_key: &str) -> bool {
        self.engine.active_shareable_slice_key(slug).as_deref() == Some(slice_key)
    }

    /// Background startup/rescan pass: resolves each local safe hero slice against `/v1/resolve-hash`
    /// and uploads deduplicated personal hero slices (`<= 160 MiB`, using deterministic `SYNC` v1 zstd
    /// compression and chunked R2 multipart uploads above 32 MiB) when not already indexed.
    /// Prioritizes the active match hero, then dedicated single-hero mods (smallest first), then
    /// multi-hero packs (smallest first), cancelling any stale/superseded uploads immediately.
    pub async fn sync_local_loadout_to_registry(&self) {
        let my_gen = self.batch_sync_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let (batch_cancel_tx, mut batch_cancel_rx) = watch::channel(false);
        {
            let mut prev = self
                .batch_cancel
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(old_tx) = prev.replace(batch_cancel_tx) {
                let _ = old_tx.send(true);
            }
        }

        let settings = self.engine.settings();
        if !settings.enabled {
            self.cancel_stale_hero_uploads("", &BTreeMap::new());
            self.engine.set_sync_progress(None);
            return;
        }
        let base_url = settings.server_url.trim_end_matches('/').to_string();
        let lib = self.engine.local_library_snapshot();
        let active_loadouts = self.engine.active_shareable_loadouts();
        self.cancel_stale_hero_uploads(&base_url, &active_loadouts);
        if active_loadouts.is_empty() {
            self.engine.set_sync_progress(None);
            return;
        }

        let local_hero = self.engine.local_hero_slug();
        let mut prioritized: Vec<(u8, u64, String, crate::engine::ActiveLocalHeroLoadout)> =
            active_loadouts
                .into_iter()
                .map(|(slug, loadout)| {
                    let is_local = local_hero.as_deref() == Some(slug.as_str());
                    let has_dedicated = loadout.skin.as_ref().is_some_and(|m| m.pack_hero_count <= 1)
                        || loadout.audio.as_ref().is_some_and(|m| m.pack_hero_count <= 1);
                    let prio = if is_local {
                        0u8
                    } else if has_dedicated {
                        1u8
                    } else {
                        2u8
                    };
                    let est_bytes = loadout.estimated_byte_size();
                    (prio, est_bytes, slug, loadout)
                })
                .collect();
        prioritized.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });

        let total = prioritized.len();
        self.batch_sync_depth.fetch_add(1, Ordering::SeqCst);
        let _progress_guard = SyncProgressGuard {
            engine: Arc::clone(&self.engine),
            batch_depth: Arc::clone(&self.batch_sync_depth),
            single_depth: Arc::clone(&self.single_sync_depth),
            batch_done_tx: Arc::clone(&self.batch_sync_done_tx),
            is_batch: true,
            counted: true,
        };
        let completed = Arc::new(AtomicUsize::new(0));
        let published_cnt = Arc::new(AtomicUsize::new(0));
        let in_flight_cnt = Arc::new(AtomicUsize::new(0));
        let cancelled_cnt = Arc::new(AtomicUsize::new(0));
        let skipped_cnt = Arc::new(AtomicUsize::new(0));
        let failed_cnt = Arc::new(AtomicUsize::new(0));
        let errors = Arc::new(Mutex::new(Vec::new()));
        self.engine.set_sync_progress(Some(UiSyncProgress {
            active: true,
            completed: 0,
            total,
            label: Some(format!("Syncing 0/{total} hero mods...")),
        }));

        eprintln!("[glamour-sync] syncing {total} shareable hero loadout(s) to {base_url}");
        let resolve_sem = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_BATCH_RESOLVES));
        let mut handles = Vec::with_capacity(total);
        let mut dispatched = 0usize;

        for (_, _, slug, loadout) in prioritized {
            if *batch_cancel_rx.borrow() {
                break;
            }
            let permit = tokio::select! {
                biased;
                _ = wait_cancelled(&mut batch_cancel_rx) => break,
                res = Arc::clone(&resolve_sem).acquire_owned() => match res {
                    Ok(p) => p,
                    Err(_) => break,
                },
            };
            dispatched += 1;
            let client = self.clone();
            let base = base_url.clone();
            let lib_arc = lib.clone();
            let completed_arc = Arc::clone(&completed);
            let published_arc = Arc::clone(&published_cnt);
            let in_flight_arc = Arc::clone(&in_flight_cnt);
            let cancelled_arc = Arc::clone(&cancelled_cnt);
            let skipped_arc = Arc::clone(&skipped_cnt);
            let failed_arc = Arc::clone(&failed_cnt);
            let errors = errors.clone();
            let batch_rx_clone = batch_cancel_rx.clone();
            let display_label = loadout.display_name();
            handles.push(tokio::spawn(async move {
                let _permit = permit;
                let outcome = if *batch_rx_clone.borrow() {
                    HeroSyncOutcome::Cancelled
                } else {
                    client
                        .sync_single_hero_loadout(&base, &lib_arc, &slug, &loadout, None)
                        .await
                };
                if let Some(reason) = outcome.failure_message() {
                    errors.lock().unwrap().push(format!("{slug} — {reason}"));
                }
                match outcome {
                    HeroSyncOutcome::Published => {
                        published_arc.fetch_add(1, Ordering::SeqCst);
                    }
                    HeroSyncOutcome::AlreadyInFlight => {
                        in_flight_arc.fetch_add(1, Ordering::SeqCst);
                    }
                    HeroSyncOutcome::Cancelled => {
                        cancelled_arc.fetch_add(1, Ordering::SeqCst);
                    }
                    HeroSyncOutcome::Blocked | HeroSyncOutcome::SkippedTooBig => {
                        skipped_arc.fetch_add(1, Ordering::SeqCst);
                    }
                    HeroSyncOutcome::Failed | HeroSyncOutcome::RateLimited => {
                        failed_arc.fetch_add(1, Ordering::SeqCst);
                    }
                }
                let done = completed_arc.fetch_add(1, Ordering::SeqCst) + 1;
                if client.batch_sync_gen.load(Ordering::Acquire) == my_gen {
                    client.engine.set_sync_progress(Some(UiSyncProgress {
                        active: done < total,
                        completed: done,
                        total,
                        label: Some(format!("Synced {done}/{total} ({display_label})")),
                    }));
                }
            }));
        }
        let undispatched = total.saturating_sub(dispatched);
        if undispatched > 0 {
            cancelled_cnt.fetch_add(undispatched, Ordering::SeqCst);
        }
        for h in handles {
            let _ = h.await;
        }
        drop(_progress_guard);

        let pub_cnt = published_cnt.load(Ordering::SeqCst);
        let inf_cnt = in_flight_cnt.load(Ordering::SeqCst);
        let can_cnt = cancelled_cnt.load(Ordering::SeqCst);
        let skip_cnt = skipped_cnt.load(Ordering::SeqCst);
        let fail_cnt = failed_cnt.load(Ordering::SeqCst);
        let superseded = self.batch_sync_gen.load(Ordering::Acquire) != my_gen;
        if !superseded && !errors.lock().unwrap().is_empty() {
            self.engine.set_sync_progress(Some(UiSyncProgress {
                active: false, completed: pub_cnt, total,
                label: Some(format!("Sync failed for {}", errors.lock().unwrap().join(", "))),
            }));
        }
        let mut details = Vec::new();
        if fail_cnt > 0 {
            details.push(format!("{fail_cnt} failed"));
        }
        if can_cnt > 0 {
            details.push(format!("{can_cnt} cancelled"));
        }
        if inf_cnt > 0 {
            details.push(format!("{inf_cnt} already in flight"));
        }
        if skip_cnt > 0 {
            details.push(format!("{skip_cnt} skipped"));
        }
        let suffix = if details.is_empty() {
            String::new()
        } else {
            format!(" ({})", details.join(", "))
        };
        if superseded {
            eprintln!(
                "[glamour-sync] loadout sync superseded: {pub_cnt}/{total} hero slice(s) published{suffix}"
            );
        } else {
            eprintln!(
                "[glamour-sync] loadout sync complete: {pub_cnt}/{total} hero slice(s) published{suffix}"
            );
        }
    }

    /// Background single-hero sync triggered immediately after switching a local skin or SFX mod:
    /// cancels any obsolete in-flight upload for `hero_slug`, deduplicates against `/v1/resolve-hash`,
    /// and uploads newly selected or combined Skin+SFX slices to R2.
    pub async fn sync_hero_loadout(&self, hero_slug: &str) {
        let settings = self.engine.settings();
        if !settings.enabled {
            self.cancel_hero_upload(hero_slug);
            return;
        }
        let base_url = settings.server_url.trim_end_matches('/').to_string();
        let lib = self.engine.local_library_snapshot();
        let active_loadouts = self.engine.active_shareable_loadouts();
        let Some(loadout) = active_loadouts.get(hero_slug) else {
            self.cancel_hero_upload(hero_slug);
            return;
        };
        let my_single_gen = self.single_sync_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let report_single = self.batch_sync_depth.load(Ordering::SeqCst) == 0;
        if report_single {
            self.single_sync_depth.fetch_add(1, Ordering::SeqCst);
        }
        let _progress_guard = SyncProgressGuard {
            engine: Arc::clone(&self.engine),
            batch_depth: Arc::clone(&self.batch_sync_depth),
            single_depth: Arc::clone(&self.single_sync_depth),
            batch_done_tx: Arc::clone(&self.batch_sync_done_tx),
            is_batch: false,
            counted: report_single,
        };
        if report_single {
            self.engine.set_sync_progress(Some(UiSyncProgress {
                active: true,
                completed: 0,
                total: 1,
                label: Some(format!("Syncing {}...", loadout.display_name())),
            }));
        }
        let outcome = self
            .sync_single_hero_loadout(
                &base_url,
                &lib,
                hero_slug,
                loadout,
                report_single.then_some(my_single_gen),
            )
            .await;
        drop(_progress_guard);
        if report_single && self.single_sync_gen.load(Ordering::Acquire) == my_single_gen
            && let Some(reason) = outcome.failure_message()
        {
            self.engine.set_sync_progress(Some(UiSyncProgress {
                active: false, completed: 0, total: 1,
                label: Some(format!("Sync failed for {hero_slug} — {reason}")),
            }));
        }
    }

    async fn sync_single_hero_loadout(
        &self,
        base_url: &str,
        lib: &crate::library::LocalModLibrary,
        slug: &str,
        loadout: &crate::engine::ActiveLocalHeroLoadout,
        report_part_progress_gen: Option<u64>,
    ) -> HeroSyncOutcome {
        let Some(slice_key) = loadout.slice_key() else {
            return HeroSyncOutcome::Cancelled;
        };
        if !self.is_loadout_still_active(slug, &slice_key) {
            return HeroSyncOutcome::Cancelled;
        }
        let split_audio = loadout.audio.as_ref().filter(|_| loadout.requires_split_upload());
        let published = self.engine.published_descriptor(&slice_key);
        if published.as_ref().is_some_and(|d| split_audio.is_none() || d.audio_layer.is_some()) {
            return HeroSyncOutcome::Published;
        }

        // Deduplicate identical in-flight uploads AND immediately cancel any superseded upload
        // for the same hero (e.g. skin-only superseded by skin+audio) so it never competes with
        // the new upload for bandwidth or heavy-upload permits.
        let Some((_upload_guard, mut cancel_rx)) =
            self.register_hero_upload(slug, base_url, &slice_key)
        else {
            return HeroSyncOutcome::AlreadyInFlight;
        };

        // Publish the skin first. A slow, blocked or failed voice pack must not
        // delay the model, and a later sync can retry just the missing layer.
        if published.as_ref().is_none_or(|d| !d.has_visuals) {
            let mut primary = loadout.clone();
            if split_audio.is_some() {
                primary.audio = None;
            }
            let upgrading_audio = published.is_some();
            let outcome = self.publish_primary(
                base_url, lib, slug, &primary, slice_key.clone(), report_part_progress_gen,
                cancel_rx.clone(), published,
            ).await;
            if upgrading_audio {
                return outcome;
            }
            if outcome != HeroSyncOutcome::Published {
                // A separate sound pack is still usable if the skin is blocked,
                // too large, or unavailable. Keep the composite key so a later
                // resync can retry the missing skin.
                if split_audio.is_some() && outcome != HeroSyncOutcome::Cancelled {
                    let mut audio_only = loadout.clone();
                    audio_only.skin = None;
                    let fallback = self.publish_primary(
                        base_url, lib, slug, &audio_only, slice_key, report_part_progress_gen,
                        cancel_rx, None,
                    ).await;
                    return outcome.with_audio_fallback(fallback);
                }
                return outcome;
            }
        }
        let Some(audio) = split_audio else {
            return HeroSyncOutcome::Published;
        };
        match self.resolve_or_upload_audio_layer(
            base_url, lib, slug, &slice_key, audio, report_part_progress_gen, &mut cancel_rx,
        ).await {
            AudioLayerPublishOutcome::Published(layer) => {
                let Some(mut desc) = self.engine.published_descriptor(&slice_key) else {
                    return HeroSyncOutcome::Cancelled;
                };
                if *cancel_rx.borrow() || !self.is_loadout_still_active(slug, &slice_key) {
                    return HeroSyncOutcome::Cancelled;
                }
                desc.has_audio = true;
                desc.audio_layer = Some(layer);
                self.engine.register_published_descriptor(slice_key, desc);
                HeroSyncOutcome::Published
            }
            AudioLayerPublishOutcome::Blocked => HeroSyncOutcome::Blocked,
            AudioLayerPublishOutcome::SkippedTooBig => HeroSyncOutcome::SkippedTooBig,
            AudioLayerPublishOutcome::Cancelled => HeroSyncOutcome::Cancelled,
            AudioLayerPublishOutcome::RateLimited => HeroSyncOutcome::RateLimited,
            AudioLayerPublishOutcome::Failed => HeroSyncOutcome::Failed,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn publish_primary(
        &self,
        base_url: &str,
        lib: &crate::library::LocalModLibrary,
        slug: &str,
        loadout: &crate::engine::ActiveLocalHeroLoadout,
        slice_key: String,
        report_part_progress_gen: Option<u64>,
        mut cancel_rx: watch::Receiver<bool>,
        published_audio: Option<HeroModDescriptor>,
    ) -> HeroSyncOutcome {
        let display_name = loadout.display_name();
        let has_visuals = loadout.skin.is_some();
        let has_audio = loadout.audio.is_some();
        // Upgrade a published sound-only fallback atomically. Re-resolving it
        // could remove working audio on a second network failure.
        let register = |key, mut desc: HeroModDescriptor| {
            if let Some(audio) = published_audio {
                desc.has_audio = true;
                desc.audio_layer = Some(AudioLayerDescriptor {
                    slice_sha256: audio.slice_sha256,
                    source: audio.source,
                    gb_mod_id: audio.gb_mod_id,
                    gb_file_id: audio.gb_file_id,
                    download_url: audio.download_url,
                    display_name: audio.display_name,
                    byte_size: audio.byte_size,
                    nsfw: audio.nsfw,
                    verified_sfw: audio.verified_sfw,
                    report_count: audio.report_count,
                });
            }
            self.engine.register_published_descriptor(key, desc);
        };
        // Raw hashes are valid only when all slots of the original mod are active.
        let single_mod = match (&loadout.skin, &loadout.audio) {
            (Some(s), None) if !s.has_both_layers() => Some(s),
            (None, Some(a)) if !a.has_both_layers() => Some(a),
            (Some(s), Some(a)) if s.id == a.id => Some(s),
            _ => None,
        };

        // 1. Check raw VPK hash first for single-mod loadouts (catches unmodified GameBanana mods cleanly).
        if let Some(m) = single_mod {
            if *cancel_rx.borrow() || !self.is_loadout_still_active(slug, &slice_key) {
                return HeroSyncOutcome::Cancelled;
            }
            match self
                .resolve_raw_vpk(base_url, m, &mut cancel_rx)
                .await
            {
                ResolveHashOutcome::Found(entry) => {
                    let report_count = entry.effective_report_count();
                    register(
                        slice_key,
                        HeroModDescriptor {
                            hero_slug: slug.to_string(),
                            slice_sha256: m.raw_vpk_sha256.clone(),
                            source: entry.source,
                            gb_mod_id: entry.gb_mod_id,
                            gb_file_id: entry.gb_file_id,
                            download_url: entry.download_url,
                            display_name,
                            byte_size: m.raw_vpk_byte_size,
                            has_visuals,
                            has_audio,
                            nsfw: entry.nsfw,
                            verified_sfw: entry.verified_sfw,
                            audio_layer: None,
                            report_count,
                        },
                    );
                    return HeroSyncOutcome::Published;
                }
                ResolveHashOutcome::Blocked => {
                    eprintln!(
                        "[glamour-sync] skipping server-blocked mod for {slug} ({})",
                        short_prefix(&m.raw_vpk_sha256, 12)
                    );
                    return HeroSyncOutcome::Blocked;
                }
                ResolveHashOutcome::Cancelled => {
                    return HeroSyncOutcome::Cancelled;
                }
                ResolveHashOutcome::NotFound => {}
            }
        }

        // Serialize heavy (> 32 MiB) slices BEFORE exporting & zstd-compressing so peak RAM stays
        // bounded to one heavy slice and superseded heavy slices are cancelled before compressing.
        let mut heavy_permit = if loadout.estimated_byte_size() > SINGLE_PUT_MAX_BYTES as u64 {
            let permit = tokio::select! {
                biased;
                _ = wait_cancelled(&mut cancel_rx) => return HeroSyncOutcome::Cancelled,
                res = self.heavy_upload_sem.acquire() => match res {
                    Ok(p) => p,
                    Err(_) => return HeroSyncOutcome::Failed,
                },
            };
            Some(permit)
        } else {
            None
        };

        if *cancel_rx.borrow() || !self.is_loadout_still_active(slug, &slice_key) {
            return HeroSyncOutcome::Cancelled;
        }

        // 2. Export only the primary slice. The audio layer has its own hash and trust policy.
        let lib_clone = lib.clone();
        let skin_clone = loadout.skin.clone();
        let audio_clone = loadout.audio.clone();
        let (vpk_bytes, vpk_sha) = match tokio::task::spawn_blocking(move || {
            lib_clone.export_combined_hero_slice_vpk(skin_clone.as_ref(), audio_clone.as_ref())
        })
        .await
        {
            Ok(Ok(pair)) => pair,
            Ok(Err(e)) => {
                eprintln!("[glamour-sync] failed to export slice for {slug}: {e}");
                return HeroSyncOutcome::Failed;
            }
            Err(e) => {
                eprintln!("[glamour-sync] export worker failed for {slug}: {e}");
                return HeroSyncOutcome::Failed;
            }
        };
        if *cancel_rx.borrow() || !self.is_loadout_still_active(slug, &slice_key) {
            return HeroSyncOutcome::Cancelled;
        }
        if vpk_bytes.len() > MAX_UNTRUSTED_VPK_BYTES {
            eprintln!(
                "[glamour-sync] skipping upload for {slug}: slice ({} bytes) exceeds {} MiB cap",
                vpk_bytes.len(),
                MAX_UNTRUSTED_VPK_BYTES / (1024 * 1024)
            );
            return HeroSyncOutcome::SkippedTooBig;
        }

        // 3. Check raw slice VPK hash first for deduplication against any existing raw upload.
        match self
            .resolve_hash(base_url, &vpk_sha, Some(&mut cancel_rx))
            .await
        {
            ResolveHashOutcome::Found(entry) => {
                let report_count = entry.effective_report_count();
                register(
                    slice_key,
                    HeroModDescriptor {
                        hero_slug: slug.to_string(),
                        slice_sha256: vpk_sha.clone(),
                        source: entry.source,
                        gb_mod_id: entry.gb_mod_id,
                        gb_file_id: entry.gb_file_id,
                        download_url: entry
                            .download_url
                            .or_else(|| Some(format!("{base_url}/v1/slices/{vpk_sha}"))),
                        display_name,
                        byte_size: vpk_bytes.len() as u64,
                        has_visuals,
                        has_audio,
                        nsfw: entry.nsfw,
                        verified_sfw: entry.verified_sfw,
                        audio_layer: None,
                        report_count,
                    },
                );
                return HeroSyncOutcome::Published;
            }
            ResolveHashOutcome::Blocked => {
                eprintln!(
                    "[glamour-sync] skipping server-blocked slice for {slug} ({})",
                    short_prefix(&vpk_sha, 12)
                );
                return HeroSyncOutcome::Blocked;
            }
            ResolveHashOutcome::Cancelled => {
                return HeroSyncOutcome::Cancelled;
            }
            ResolveHashOutcome::NotFound => {}
        }

        // 4. For slices > 32 MiB, compress with deterministic SYNC v1 zstd if it saves >= 10%.
        let raw_len = vpk_bytes.len();
        let vpk_sha_orig = vpk_sha.clone();
        let (wire_bytes, wire_sha, was_compressed) = match tokio::task::spawn_blocking(move || {
            prepare_wire_slice(vpk_bytes, vpk_sha)
        })
        .await
        {
            Ok(res) => res,
            Err(e) => {
                eprintln!("[glamour-sync] compression worker failed for {slug}: {e}");
                return HeroSyncOutcome::Failed;
            }
        };
        if *cancel_rx.borrow() || !self.is_loadout_still_active(slug, &slice_key) {
            return HeroSyncOutcome::Cancelled;
        }
        if was_compressed {
            eprintln!(
                "[glamour-sync] zstd-compressed {slug} slice: {:.2} MiB -> {:.2} MiB ({:.0}% saved)",
                raw_len as f64 / (1024.0 * 1024.0),
                wire_bytes.len() as f64 / (1024.0 * 1024.0),
                100.0 * (1.0 - (wire_bytes.len() as f64 / raw_len.max(1) as f64))
            );
            if wire_sha != vpk_sha_orig {
                match self
                    .resolve_hash(base_url, &wire_sha, Some(&mut cancel_rx))
                    .await
                {
                    ResolveHashOutcome::Found(entry) => {
                        let report_count = entry.effective_report_count();
                        register(
                            slice_key,
                            HeroModDescriptor {
                                hero_slug: slug.to_string(),
                                slice_sha256: wire_sha.clone(),
                                source: entry.source,
                                gb_mod_id: entry.gb_mod_id,
                                gb_file_id: entry.gb_file_id,
                                download_url: entry
                                    .download_url
                                    .or_else(|| Some(format!("{base_url}/v1/slices/{wire_sha}"))),
                                display_name,
                                byte_size: wire_bytes.len() as u64,
                                has_visuals,
                                has_audio,
                                nsfw: entry.nsfw,
                                verified_sfw: entry.verified_sfw,
                                audio_layer: None,
                                report_count,
                            },
                        );
                        return HeroSyncOutcome::Published;
                    }
                    ResolveHashOutcome::Blocked => {
                        eprintln!(
                            "[glamour-sync] skipping server-blocked wire slice for {slug} ({})",
                            short_prefix(&wire_sha, 12)
                        );
                        return HeroSyncOutcome::Blocked;
                    }
                    ResolveHashOutcome::Cancelled => {
                        return HeroSyncOutcome::Cancelled;
                    }
                    ResolveHashOutcome::NotFound => {}
                }
            }
        }

        // Strict permit acquisition order: `heavy_upload_sem` (1 permit) BEFORE `upload_sem` (2 permits)
        // so concurrent light + heavy uploads are globally bounded and 100% deadlock-free.
        if wire_bytes.len() > SINGLE_PUT_MAX_BYTES && heavy_permit.is_none() {
            let permit = tokio::select! {
                biased;
                _ = wait_cancelled(&mut cancel_rx) => return HeroSyncOutcome::Cancelled,
                res = self.heavy_upload_sem.acquire() => match res {
                    Ok(p) => p,
                    Err(_) => return HeroSyncOutcome::Failed,
                },
            };
            heavy_permit = Some(permit);
        } else if wire_bytes.len() <= SINGLE_PUT_MAX_BYTES {
            // Compression shrank this slice <= 32 MiB: release the heavy permit before uploading.
            drop(heavy_permit.take());
        }

        let _upload_permit = tokio::select! {
            biased;
            _ = wait_cancelled(&mut cancel_rx) => return HeroSyncOutcome::Cancelled,
            res = self.upload_sem.acquire() => match res {
                Ok(p) => p,
                Err(_) => return HeroSyncOutcome::Failed,
            },
        };
        if *cancel_rx.borrow() || !self.is_loadout_still_active(slug, &slice_key) {
            return HeroSyncOutcome::Cancelled;
        }

        let wire_len = wire_bytes.len() as u64;
        let upload_outcome = if wire_bytes.len() <= SINGLE_PUT_MAX_BYTES {
            self.upload_slice(
                base_url,
                &wire_sha,
                wire_bytes,
                slug,
                &display_name,
                has_visuals,
                has_audio,
                Some(&mut cancel_rx),
            )
            .await
        } else {
            self.upload_slice_multipart_inner(
                base_url,
                &wire_sha,
                &wire_bytes,
                MULTIPART_PART_BYTES,
                slug,
                &display_name,
                has_visuals,
                has_audio,
                report_part_progress_gen,
                Some(&mut cancel_rx),
            )
            .await
        };

        // Release upload permits immediately after network transfer finishes.
        drop(_upload_permit);
        drop(heavy_permit);

        match upload_outcome {
            UploadAttemptOutcome::Uploaded(entry_opt) => {
                if entry_opt.as_ref().is_some_and(|e| e.blocked) {
                    eprintln!(
                        "[glamour-sync] uploaded slice for {slug} ({}) is server-blocked; not announcing",
                        short_prefix(&wire_sha, 12)
                    );
                    return HeroSyncOutcome::Blocked;
                }
                let desc = match entry_opt {
                    Some(entry) => {
                        let report_count = entry.effective_report_count();
                        HeroModDescriptor {
                            hero_slug: slug.to_string(),
                            slice_sha256: wire_sha.clone(),
                            source: entry.source,
                            gb_mod_id: entry.gb_mod_id,
                            gb_file_id: entry.gb_file_id,
                            download_url: entry
                                .download_url
                                .or_else(|| Some(format!("{base_url}/v1/slices/{wire_sha}"))),
                            display_name,
                            byte_size: wire_len,
                            has_visuals,
                            has_audio,
                            nsfw: entry.nsfw,
                            verified_sfw: entry.verified_sfw,
                            audio_layer: None,
                            report_count,
                        }
                    }
                    None => HeroModDescriptor {
                        hero_slug: slug.to_string(),
                        slice_sha256: wire_sha.clone(),
                        source: "r2".into(),
                        gb_mod_id: None,
                        gb_file_id: None,
                        download_url: Some(format!("{base_url}/v1/slices/{wire_sha}")),
                        display_name,
                        byte_size: wire_len,
                        has_visuals,
                        has_audio,
                        nsfw: false,
                        verified_sfw: false,
                        audio_layer: None,
                        report_count: None,
                    },
                };
                register(slice_key, desc);
                HeroSyncOutcome::Published
            }
            UploadAttemptOutcome::Cancelled => {
                eprintln!(
                    "[glamour-sync] cancelled superseded upload for {slug} ({})",
                    short_prefix(&wire_sha, 12)
                );
                HeroSyncOutcome::Cancelled
            }
            UploadAttemptOutcome::RateLimited => HeroSyncOutcome::RateLimited,
            UploadAttemptOutcome::Failed => HeroSyncOutcome::Failed,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn resolve_or_upload_audio_layer(
        &self,
        base_url: &str,
        lib: &crate::library::LocalModLibrary,
        slug: &str,
        slice_key: &str,
        audio: &crate::library::LocalHeroMod,
        report_part_progress_gen: Option<u64>,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> AudioLayerPublishOutcome {
        let audio_name = audio.display_name.clone();
        if *cancel_rx.borrow() || !self.is_loadout_still_active(slug, slice_key) {
            return AudioLayerPublishOutcome::Cancelled;
        }

        // 1. Check raw VPK hash first when the audio mod is audio-only.
        if !audio.has_both_layers() {
            match self
                .resolve_raw_vpk(base_url, audio, cancel_rx)
                .await
            {
                ResolveHashOutcome::Found(entry) => {
                    let report_count = entry.effective_report_count();
                    let download_url = if entry.source == "gamebanana" {
                        entry.download_url
                    } else {
                        entry.download_url.or_else(|| {
                            Some(format!("{base_url}/v1/slices/{}", audio.raw_vpk_sha256))
                        })
                    };
                    return AudioLayerPublishOutcome::Published(AudioLayerDescriptor {
                        slice_sha256: audio.raw_vpk_sha256.clone(),
                        source: entry.source,
                        gb_mod_id: entry.gb_mod_id,
                        gb_file_id: entry.gb_file_id,
                        download_url,
                        display_name: audio_name,
                        byte_size: audio.raw_vpk_byte_size,
                        nsfw: entry.nsfw,
                        verified_sfw: entry.verified_sfw,
                        report_count,
                    });
                }
                ResolveHashOutcome::Blocked => return AudioLayerPublishOutcome::Blocked,
                ResolveHashOutcome::Cancelled => return AudioLayerPublishOutcome::Cancelled,
                ResolveHashOutcome::NotFound => {}
            }
        }

        let mut heavy_permit = if audio.audio_byte_size() > SINGLE_PUT_MAX_BYTES as u64 {
            let permit = tokio::select! {
                biased;
                _ = wait_cancelled(cancel_rx) => return AudioLayerPublishOutcome::Cancelled,
                res = self.heavy_upload_sem.acquire() => match res {
                    Ok(p) => p,
                    Err(_) => return AudioLayerPublishOutcome::Failed,
                },
            };
            Some(permit)
        } else {
            None
        };
        if *cancel_rx.borrow() || !self.is_loadout_still_active(slug, slice_key) {
            return AudioLayerPublishOutcome::Cancelled;
        }

        // 2. Export standalone audio-only slice VPK.
        let lib_clone = lib.clone();
        let audio_clone = audio.clone();
        let (vpk_bytes, vpk_sha) = match tokio::task::spawn_blocking(move || {
            lib_clone.export_combined_hero_slice_vpk(None, Some(&audio_clone))
        })
        .await
        {
            Ok(Ok(pair)) => pair,
            Ok(Err(e)) => {
                eprintln!("[glamour-sync] failed to export audio_layer slice for {slug}: {e}");
                return AudioLayerPublishOutcome::Failed;
            }
            Err(e) => {
                eprintln!("[glamour-sync] audio_layer export worker failed for {slug}: {e}");
                return AudioLayerPublishOutcome::Failed;
            }
        };
        if *cancel_rx.borrow() || !self.is_loadout_still_active(slug, slice_key) {
            return AudioLayerPublishOutcome::Cancelled;
        }
        if vpk_bytes.len() > MAX_UNTRUSTED_VPK_BYTES {
            return AudioLayerPublishOutcome::SkippedTooBig;
        }

        // 3. Deduplicate against raw audio slice hash.
        match self.resolve_hash(base_url, &vpk_sha, Some(cancel_rx)).await {
            ResolveHashOutcome::Found(entry) => {
                let report_count = entry.effective_report_count();
                let download_url = if entry.source == "gamebanana" {
                    entry.download_url
                } else {
                    entry
                        .download_url
                        .or_else(|| Some(format!("{base_url}/v1/slices/{vpk_sha}")))
                };
                return AudioLayerPublishOutcome::Published(AudioLayerDescriptor {
                    slice_sha256: vpk_sha,
                    source: entry.source,
                    gb_mod_id: entry.gb_mod_id,
                    gb_file_id: entry.gb_file_id,
                    download_url,
                    display_name: audio_name,
                    byte_size: vpk_bytes.len() as u64,
                    nsfw: entry.nsfw,
                    verified_sfw: entry.verified_sfw,
                    report_count,
                });
            }
            ResolveHashOutcome::Blocked => return AudioLayerPublishOutcome::Blocked,
            ResolveHashOutcome::Cancelled => return AudioLayerPublishOutcome::Cancelled,
            ResolveHashOutcome::NotFound => {}
        }

        // 4. Optional zstd wire compression for > 32 MiB audio layers.
        let vpk_sha_orig = vpk_sha.clone();
        let (wire_bytes, wire_sha, was_compressed) = match tokio::task::spawn_blocking(move || {
            prepare_wire_slice(vpk_bytes, vpk_sha)
        })
        .await
        {
            Ok(res) => res,
            Err(_) => return AudioLayerPublishOutcome::Failed,
        };
        if *cancel_rx.borrow() || !self.is_loadout_still_active(slug, slice_key) {
            return AudioLayerPublishOutcome::Cancelled;
        }
        if was_compressed && wire_sha != vpk_sha_orig {
            match self
                .resolve_hash(base_url, &wire_sha, Some(cancel_rx))
                .await
            {
                ResolveHashOutcome::Found(entry) => {
                    let report_count = entry.effective_report_count();
                    let download_url = if entry.source == "gamebanana" {
                        entry.download_url
                    } else {
                        entry
                            .download_url
                            .or_else(|| Some(format!("{base_url}/v1/slices/{wire_sha}")))
                    };
                    return AudioLayerPublishOutcome::Published(AudioLayerDescriptor {
                        slice_sha256: wire_sha,
                        source: entry.source,
                        gb_mod_id: entry.gb_mod_id,
                        gb_file_id: entry.gb_file_id,
                        download_url,
                        display_name: audio_name,
                        byte_size: wire_bytes.len() as u64,
                        nsfw: entry.nsfw,
                        verified_sfw: entry.verified_sfw,
                        report_count,
                    });
                }
                ResolveHashOutcome::Blocked => return AudioLayerPublishOutcome::Blocked,
                ResolveHashOutcome::Cancelled => return AudioLayerPublishOutcome::Cancelled,
                ResolveHashOutcome::NotFound => {}
            }
        }

        if wire_bytes.len() > SINGLE_PUT_MAX_BYTES && heavy_permit.is_none() {
            let permit = tokio::select! {
                biased;
                _ = wait_cancelled(cancel_rx) => return AudioLayerPublishOutcome::Cancelled,
                res = self.heavy_upload_sem.acquire() => match res {
                    Ok(p) => p,
                    Err(_) => return AudioLayerPublishOutcome::Failed,
                },
            };
            heavy_permit = Some(permit);
        } else if wire_bytes.len() <= SINGLE_PUT_MAX_BYTES {
            drop(heavy_permit.take());
        }

        let _upload_permit = tokio::select! {
            biased;
            _ = wait_cancelled(cancel_rx) => return AudioLayerPublishOutcome::Cancelled,
            res = self.upload_sem.acquire() => match res {
                Ok(p) => p,
                Err(_) => return AudioLayerPublishOutcome::Failed,
            },
        };
        if *cancel_rx.borrow() || !self.is_loadout_still_active(slug, slice_key) {
            return AudioLayerPublishOutcome::Cancelled;
        }

        let wire_len = wire_bytes.len() as u64;
        let upload_outcome = if wire_bytes.len() <= SINGLE_PUT_MAX_BYTES {
            self.upload_slice(
                base_url,
                &wire_sha,
                wire_bytes,
                slug,
                &audio_name,
                false,
                true,
                Some(cancel_rx),
            )
            .await
        } else {
            self.upload_slice_multipart_inner(
                base_url,
                &wire_sha,
                &wire_bytes,
                MULTIPART_PART_BYTES,
                slug,
                &audio_name,
                false,
                true,
                report_part_progress_gen,
                Some(cancel_rx),
            )
            .await
        };

        drop(_upload_permit);
        drop(heavy_permit);

        match upload_outcome {
            UploadAttemptOutcome::Uploaded(entry_opt) => {
                if entry_opt.as_ref().is_some_and(|e| e.blocked) {
                    return AudioLayerPublishOutcome::Blocked;
                }
                let layer = match entry_opt {
                    Some(entry) => {
                        let report_count = entry.effective_report_count();
                        AudioLayerDescriptor {
                            slice_sha256: wire_sha.clone(),
                            source: entry.source,
                            gb_mod_id: entry.gb_mod_id,
                            gb_file_id: entry.gb_file_id,
                            download_url: entry
                                .download_url
                                .or_else(|| Some(format!("{base_url}/v1/slices/{wire_sha}"))),
                            display_name: audio_name,
                            byte_size: wire_len,
                            nsfw: entry.nsfw,
                            verified_sfw: entry.verified_sfw,
                            report_count,
                        }
                    }
                    None => AudioLayerDescriptor {
                        slice_sha256: wire_sha.clone(),
                        source: "r2".into(),
                        gb_mod_id: None,
                        gb_file_id: None,
                        download_url: Some(format!("{base_url}/v1/slices/{wire_sha}")),
                        display_name: audio_name,
                        byte_size: wire_len,
                        nsfw: false,
                        verified_sfw: false,
                        report_count: None,
                    },
                };
                AudioLayerPublishOutcome::Published(layer)
            }
            UploadAttemptOutcome::Cancelled => AudioLayerPublishOutcome::Cancelled,
            UploadAttemptOutcome::RateLimited => AudioLayerPublishOutcome::RateLimited,
            UploadAttemptOutcome::Failed => AudioLayerPublishOutcome::Failed,
        }
    }

    async fn resolve_raw_vpk(
        &self,
        base_url: &str,
        local_mod: &crate::library::LocalHeroMod,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> ResolveHashOutcome {
        // A raw hash names the entire pack. If it exceeds the descriptor limit,
        // fall through to per-hero export while still honoring registry blocks.
        match self
            .resolve_hash(base_url, &local_mod.raw_vpk_sha256, Some(cancel_rx))
            .await
        {
            ResolveHashOutcome::Found(_) if local_mod.raw_vpk_byte_size > MAX_DIRECT_SLICE_BYTES as u64 => {
                ResolveHashOutcome::NotFound
            }
            outcome => outcome,
        }
    }

    async fn resolve_hash(
        &self,
        base_url: &str,
        sha256: &str,
        cancel_rx: Option<&mut watch::Receiver<bool>>,
    ) -> ResolveHashOutcome {
        if is_cancelled_opt(cancel_rx.as_deref()) {
            return ResolveHashOutcome::Cancelled;
        }
        // A temporary lookup failure must not immediately turn a known
        // GameBanana mod into an unrelated custom slice.
        let lookup = async {
            let mut attempt = 0;
            loop {
                let response = self.http
                    .post(format!("{base_url}/v1/resolve-hash"))
                    .json(&serde_json::json!({ "sha256": sha256 }))
                    .send().await;
                let can_retry = attempt + 1 < FETCH_MAX_ATTEMPTS;
                let delay = match response {
                    Ok(r) if !r.status().is_success() => {
                        if !can_retry || !is_retryable_http_status(r.status()) {
                            eprintln!("[glamour-sync] resolve-hash({}) failed HTTP {}", short_prefix(sha256, 12), r.status());
                            return None;
                        }
                        retry_backoff_duration(attempt, Some(r.headers()))
                    }
                    Ok(r) => match r.json::<ResolveHashResp>().await {
                        Ok(body) => return Some(body),
                        Err(e) if can_retry && e.is_body() => retry_backoff_duration(attempt, None),
                        Err(_) => return None,
                    },
                    Err(e) => {
                        if !can_retry {
                            eprintln!("[glamour-sync] resolve-hash({}) transport error: {}",
                                short_prefix(sha256, 12), format_reqwest_error(&e));
                            return None;
                        }
                        retry_backoff_duration(attempt, None)
                    }
                };
                tokio::time::sleep(delay).await;
                attempt += 1;
            }
        };
        let Some(body) = tokio::select!(
            biased;
            _ = wait_cancelled_opt(cancel_rx) => return ResolveHashOutcome::Cancelled,
            body = lookup => body,
        ) else {
            return ResolveHashOutcome::NotFound;
        };
        if body.found
            && let Some(entry) = body.entry
        {
            if entry.blocked {
                ResolveHashOutcome::Blocked
            } else {
                ResolveHashOutcome::Found(entry)
            }
        } else {
            ResolveHashOutcome::NotFound
        }
    }

    /// Public wrapper around `upload_slice` exposing server-returned `ModIndexEntry` metadata.
    #[allow(clippy::too_many_arguments)]
    pub async fn upload_slice_with_meta(
        &self,
        base_url: &str,
        sha256: &str,
        bytes: &[u8],
        hero_slug: &str,
        display_name: &str,
        has_visuals: bool,
        has_audio: bool,
    ) -> Option<Option<ModIndexEntry>> {
        match self
            .upload_slice(
                base_url,
                sha256,
                bytes.to_vec(),
                hero_slug,
                display_name,
                has_visuals,
                has_audio,
                None,
            )
            .await
        {
            UploadAttemptOutcome::Uploaded(entry) => Some(entry),
            UploadAttemptOutcome::Cancelled | UploadAttemptOutcome::Failed | UploadAttemptOutcome::RateLimited => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn upload_slice(
        &self,
        base_url: &str,
        sha256: &str,
        bytes: Vec<u8>,
        hero_slug: &str,
        display_name: &str,
        has_visuals: bool,
        has_audio: bool,
        mut cancel_rx: Option<&mut watch::Receiver<bool>>,
    ) -> UploadAttemptOutcome {
        let safe_name = sanitize_header_ascii(display_name);
        let timeout = upload_request_timeout(bytes.len());
        let shared_body = Bytes::from(bytes);
        let mut clock_retried = false;
        let mut attempt = 0usize;

        while attempt < UPLOAD_MAX_ATTEMPTS {
            if is_cancelled_opt(cancel_rx.as_deref()) {
                return UploadAttemptOutcome::Cancelled;
            }
            let (ts, sig, req_offset) = self.sign_request_with_offset("put_slice", sha256);
            let req_fut = self
                .upload_http
                .put(format!("{base_url}/v1/slices/{sha256}"))
                .timeout(timeout)
                .header("X-Glamour-PubKey", &self.engine.identity.pub_key_hex)
                .header("X-Glamour-Ts", ts.to_string())
                .header("X-Glamour-Sig", sig)
                .header("X-Glamour-Hero", hero_slug)
                .header("X-Glamour-Name", &safe_name)
                .header("X-Glamour-Has-Visuals", if has_visuals { "true" } else { "false" })
                .header("X-Glamour-Has-Audio", if has_audio { "true" } else { "false" })
                .body(shared_body.clone())
                .send();
            let resp = tokio::select! {
                biased;
                _ = wait_cancelled_opt(cancel_rx.as_deref_mut()) => {
                    return UploadAttemptOutcome::Cancelled;
                }
                res = req_fut => res,
            };
            match resp {
                Ok(r) if r.status().is_success() => {
                    let parsed = r.json::<UploadSliceResp>().await.ok().and_then(|u| u.entry);
                    return UploadAttemptOutcome::Uploaded(parsed);
                }
                Ok(r) if r.status() == reqwest::StatusCode::UNAUTHORIZED
                    && !clock_retried
                    && self.maybe_learn_clock_offset(r.headers(), req_offset) =>
                {
                    clock_retried = true;
                    continue;
                }
                Ok(r) if is_retryable_http_status(r.status()) && attempt + 1 < UPLOAD_MAX_ATTEMPTS => {
                    let delay = retry_backoff_duration(attempt, Some(r.headers()));
                    let status = r.status();
                    eprintln!(
                        "[glamour-sync] upload_slice({hero_slug}, {}) HTTP {status}; retrying in {}ms",
                        short_prefix(sha256, 12),
                        delay.as_millis()
                    );
                    if sleep_or_cancel(delay, cancel_rx.as_deref_mut()).await {
                        return UploadAttemptOutcome::Cancelled;
                    }
                    attempt += 1;
                }
                Ok(r) => {
                    let status = r.status();
                    let body = r.text().await.unwrap_or_default();
                    eprintln!(
                        "[glamour-sync] upload_slice({hero_slug}, {}) failed HTTP {status}: {body}",
                        short_prefix(sha256, 12)
                    );
                    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                        return UploadAttemptOutcome::RateLimited;
                    }
                    return UploadAttemptOutcome::Failed;
                }
                Err(e) if attempt + 1 < UPLOAD_MAX_ATTEMPTS => {
                    let delay = retry_backoff_duration(attempt, None);
                    eprintln!(
                        "[glamour-sync] upload_slice({hero_slug}, {}) transport error ({}); retrying in {}ms",
                        short_prefix(sha256, 12),
                        format_reqwest_error(&e),
                        delay.as_millis()
                    );
                    if sleep_or_cancel(delay, cancel_rx.as_deref_mut()).await {
                        return UploadAttemptOutcome::Cancelled;
                    }
                    attempt += 1;
                }
                Err(e) => {
                    eprintln!(
                        "[glamour-sync] upload_slice({hero_slug}, {}) transport error: {}",
                        short_prefix(sha256, 12),
                        format_reqwest_error(&e)
                    );
                    return UploadAttemptOutcome::Failed;
                }
            }
        }
        UploadAttemptOutcome::Failed
    }

    /// Uploads a slice (raw VPK or `SYNC` v1 zstd bundle) using chunked R2 multipart upload
    /// (`init` -> `part` uploads -> `complete`), aborting cleanly on failure so orphaned R2 parts
    /// are never leaked.
    #[allow(clippy::too_many_arguments)]
    pub async fn upload_slice_multipart(
        &self,
        base_url: &str,
        sha256: &str,
        bytes: &[u8],
        part_size: usize,
        hero_slug: &str,
        display_name: &str,
        has_visuals: bool,
        has_audio: bool,
        report_part_progress: bool,
    ) -> bool {
        let progress_gen = if report_part_progress {
            Some(self.single_sync_gen.load(Ordering::Acquire))
        } else {
            None
        };
        matches!(
            self.upload_slice_multipart_inner(
                base_url,
                sha256,
                bytes,
                part_size,
                hero_slug,
                display_name,
                has_visuals,
                has_audio,
                progress_gen,
                None,
            )
            .await,
            UploadAttemptOutcome::Uploaded(_)
        )
    }

    #[allow(clippy::too_many_arguments)]
    async fn upload_slice_multipart_inner(
        &self,
        base_url: &str,
        sha256: &str,
        bytes: &[u8],
        part_size: usize,
        hero_slug: &str,
        display_name: &str,
        has_visuals: bool,
        has_audio: bool,
        report_part_progress_gen: Option<u64>,
        mut cancel_rx: Option<&mut watch::Receiver<bool>>,
    ) -> UploadAttemptOutcome {
        if bytes.is_empty() || part_size == 0 {
            return UploadAttemptOutcome::Failed;
        }
        if is_cancelled_opt(cancel_rx.as_deref()) {
            return UploadAttemptOutcome::Cancelled;
        }
        let base_clean = base_url.trim_end_matches('/');
        let safe_name = sanitize_header_ascii(display_name);

        // 1. Initialize multipart session with bound auth payload: sha256("{sha256}:{body_sha}").
        let init_body = serde_json::json!({ "totalBytes": bytes.len() }).to_string();
        let init_body_sha = sha256_hex(init_body.as_bytes());
        let init_auth_payload = sha256_hex(format!("{sha256}:{init_body_sha}").as_bytes());

        let mut init_resp_opt = None;
        let mut clock_retried = false;
        let mut attempt = 0usize;
        while attempt < UPLOAD_MAX_ATTEMPTS {
            if is_cancelled_opt(cancel_rx.as_deref()) {
                return UploadAttemptOutcome::Cancelled;
            }
            let (init_ts, init_sig, init_req_offset) =
                self.sign_request_with_offset("multipart_init", &init_auth_payload);
            let req_fut = self
                .http
                .post(format!("{base_clean}/v1/slices/{sha256}/multipart/init"))
                .header("Content-Type", "application/json")
                .header("X-Glamour-PubKey", &self.engine.identity.pub_key_hex)
                .header("X-Glamour-Ts", init_ts.to_string())
                .header("X-Glamour-Sig", init_sig)
                .header("X-Glamour-Hero", hero_slug)
                .header("X-Glamour-Name", &safe_name)
                .header("X-Glamour-Has-Visuals", if has_visuals { "true" } else { "false" })
                .header("X-Glamour-Has-Audio", if has_audio { "true" } else { "false" })
                .body(init_body.clone())
                .send();
            let resp = tokio::select! {
                biased;
                _ = wait_cancelled_opt(cancel_rx.as_deref_mut()) => {
                    return UploadAttemptOutcome::Cancelled;
                }
                res = req_fut => res,
            };
            match resp {
                Ok(r) if r.status().is_success() => {
                    init_resp_opt = Some(r);
                    break;
                }
                Ok(r) if r.status() == reqwest::StatusCode::UNAUTHORIZED
                    && !clock_retried
                    && self.maybe_learn_clock_offset(r.headers(), init_req_offset) =>
                {
                    clock_retried = true;
                    continue;
                }
                Ok(r) if is_retryable_http_status(r.status()) && attempt + 1 < UPLOAD_MAX_ATTEMPTS => {
                    let delay = retry_backoff_duration(attempt, Some(r.headers()));
                    let status = r.status();
                    eprintln!(
                        "[glamour-sync] multipart init({hero_slug}, {}) HTTP {status}; retrying in {}ms",
                        short_prefix(sha256, 12),
                        delay.as_millis()
                    );
                    if sleep_or_cancel(delay, cancel_rx.as_deref_mut()).await {
                        return UploadAttemptOutcome::Cancelled;
                    }
                    attempt += 1;
                }
                Ok(r) => {
                    let status = r.status();
                    let body = r.text().await.unwrap_or_default();
                    eprintln!(
                        "[glamour-sync] multipart init({hero_slug}, {}) failed HTTP {status}: {body}",
                        short_prefix(sha256, 12)
                    );
                    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                        return UploadAttemptOutcome::RateLimited;
                    }
                    return UploadAttemptOutcome::Failed;
                }
                Err(e) if attempt + 1 < UPLOAD_MAX_ATTEMPTS => {
                    let delay = retry_backoff_duration(attempt, None);
                    eprintln!(
                        "[glamour-sync] multipart init({hero_slug}, {}) transport error ({}); retrying in {}ms",
                        short_prefix(sha256, 12),
                        format_reqwest_error(&e),
                        delay.as_millis()
                    );
                    if sleep_or_cancel(delay, cancel_rx.as_deref_mut()).await {
                        return UploadAttemptOutcome::Cancelled;
                    }
                    attempt += 1;
                }
                Err(e) => {
                    eprintln!(
                        "[glamour-sync] multipart init({hero_slug}, {}) transport error: {}",
                        short_prefix(sha256, 12),
                        format_reqwest_error(&e)
                    );
                    return UploadAttemptOutcome::Failed;
                }
            }
        }
        let Some(init_resp) = init_resp_opt else {
            return UploadAttemptOutcome::Failed;
        };

        let init_parsed: MultipartInitResp = match init_resp.json().await {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[glamour-sync] multipart init invalid JSON: {e}");
                return UploadAttemptOutcome::Failed;
            }
        };
        if init_parsed.deduplicated {
            return UploadAttemptOutcome::Uploaded(init_parsed.entry);
        }
        let Some(upload_id) = init_parsed.upload_id.filter(|id| !id.is_empty()) else {
            eprintln!("[glamour-sync] multipart init missing uploadId");
            return UploadAttemptOutcome::Failed;
        };
        let encoded_upload_id = encode_path_segment(&upload_id);

        // 2. Upload bounded chunks sequentially with size-aware timeouts & instant cancellation.
        let total_parts = bytes.len().div_ceil(part_size);
        let mut completed_parts = Vec::with_capacity(total_parts);

        for (idx, chunk) in bytes.chunks(part_size).enumerate() {
            if is_cancelled_opt(cancel_rx.as_deref()) {
                self.spawn_abort_multipart_upload(base_clean, sha256, &upload_id, &encoded_upload_id);
                return UploadAttemptOutcome::Cancelled;
            }
            let part_number = idx + 1;
            if let Some(single_gen) = report_part_progress_gen
                && self.batch_sync_depth.load(Ordering::SeqCst) == 0
                && self.single_sync_gen.load(Ordering::Acquire) == single_gen
            {
                self.engine.set_sync_progress(Some(UiSyncProgress {
                    active: true,
                    completed: idx,
                    total: total_parts,
                    label: Some(format!("Uploading {display_name} ({part_number}/{total_parts})")),
                }));
            }

            let part_sha = sha256_hex(chunk);
            let auth_payload = sha256_hex(
                format!("{sha256}:{upload_id}:{part_number}:{part_sha}").as_bytes(),
            );
            let part_url = format!(
                "{base_clean}/v1/slices/{sha256}/multipart/{encoded_upload_id}/part/{part_number}"
            );
            let part_timeout = upload_request_timeout(chunk.len());
            let part_body = Bytes::copy_from_slice(chunk);

            let mut part_resp_opt = None;
            let mut part_clock_retried = false;
            let mut part_attempt = 0usize;
            while part_attempt < UPLOAD_MAX_ATTEMPTS {
                if is_cancelled_opt(cancel_rx.as_deref()) {
                    self.spawn_abort_multipart_upload(
                        base_clean,
                        sha256,
                        &upload_id,
                        &encoded_upload_id,
                    );
                    return UploadAttemptOutcome::Cancelled;
                }
                let (ts, sig, part_req_offset) =
                    self.sign_request_with_offset("multipart_part", &auth_payload);
                let req_fut = self
                    .upload_http
                    .put(&part_url)
                    .timeout(part_timeout)
                    .header("X-Glamour-PubKey", &self.engine.identity.pub_key_hex)
                    .header("X-Glamour-Ts", ts.to_string())
                    .header("X-Glamour-Sig", sig)
                    .body(part_body.clone())
                    .send();
                let resp = tokio::select! {
                    biased;
                    _ = wait_cancelled_opt(cancel_rx.as_deref_mut()) => {
                        self.spawn_abort_multipart_upload(
                            base_clean,
                            sha256,
                            &upload_id,
                            &encoded_upload_id,
                        );
                        return UploadAttemptOutcome::Cancelled;
                    }
                    res = req_fut => res,
                };
                match resp {
                    Ok(r) if r.status().is_success() => {
                        part_resp_opt = Some(r);
                        break;
                    }
                    Ok(r) if r.status() == reqwest::StatusCode::UNAUTHORIZED
                        && !part_clock_retried
                        && self.maybe_learn_clock_offset(r.headers(), part_req_offset) =>
                    {
                        part_clock_retried = true;
                        continue;
                    }
                    Ok(r) if is_retryable_http_status(r.status())
                        && part_attempt + 1 < UPLOAD_MAX_ATTEMPTS =>
                    {
                        let delay = retry_backoff_duration(part_attempt, Some(r.headers()));
                        let status = r.status();
                        eprintln!(
                            "[glamour-sync] multipart part {part_number}/{total_parts} ({hero_slug}) HTTP {status}; retrying in {}ms",
                            delay.as_millis()
                        );
                        if sleep_or_cancel(delay, cancel_rx.as_deref_mut()).await {
                            self.spawn_abort_multipart_upload(
                                base_clean,
                                sha256,
                                &upload_id,
                                &encoded_upload_id,
                            );
                            return UploadAttemptOutcome::Cancelled;
                        }
                        part_attempt += 1;
                    }
                    Ok(r) => {
                        let status = r.status();
                        let body = r.text().await.unwrap_or_default();
                        eprintln!(
                            "[glamour-sync] multipart part {part_number}/{total_parts} ({hero_slug}) failed HTTP {status}: {body}"
                        );
                        self.abort_multipart_upload(
                            base_clean,
                            sha256,
                            &upload_id,
                            &encoded_upload_id,
                        )
                        .await;
                        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                            return UploadAttemptOutcome::RateLimited;
                        }
                        return UploadAttemptOutcome::Failed;
                    }
                    Err(e) if part_attempt + 1 < UPLOAD_MAX_ATTEMPTS => {
                        let delay = retry_backoff_duration(part_attempt, None);
                        eprintln!(
                            "[glamour-sync] multipart part {part_number}/{total_parts} ({hero_slug}) error ({}); retrying in {}ms",
                            format_reqwest_error(&e),
                            delay.as_millis()
                        );
                        if sleep_or_cancel(delay, cancel_rx.as_deref_mut()).await {
                            self.spawn_abort_multipart_upload(
                                base_clean,
                                sha256,
                                &upload_id,
                                &encoded_upload_id,
                            );
                            return UploadAttemptOutcome::Cancelled;
                        }
                        part_attempt += 1;
                    }
                    Err(e) => {
                        eprintln!(
                            "[glamour-sync] multipart part {part_number}/{total_parts} ({hero_slug}) error: {}",
                            format_reqwest_error(&e)
                        );
                        self.abort_multipart_upload(
                            base_clean,
                            sha256,
                            &upload_id,
                            &encoded_upload_id,
                        )
                        .await;
                        return UploadAttemptOutcome::Failed;
                    }
                }
            }
            let part_resp = match part_resp_opt {
                Some(r) => r,
                None => {
                    self.abort_multipart_upload(
                        base_clean,
                        sha256,
                        &upload_id,
                        &encoded_upload_id,
                    )
                    .await;
                    return UploadAttemptOutcome::Failed;
                }
            };

            let parsed_part: MultipartPartResp = match part_resp.json().await {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("[glamour-sync] multipart part response parse error: {e}");
                    self.abort_multipart_upload(base_clean, sha256, &upload_id, &encoded_upload_id)
                        .await;
                    return UploadAttemptOutcome::Failed;
                }
            };
            completed_parts.push(MultipartCompletePart {
                part_number: parsed_part.part_number,
                etag: parsed_part.etag,
            });
        }

        // 3. Complete multipart upload with bound auth payload: sha256("{sha256}:{upload_id}:{body_sha}").
        let complete_body = serde_json::json!({ "parts": completed_parts }).to_string();
        let complete_body_sha = sha256_hex(complete_body.as_bytes());
        let complete_auth_payload =
            sha256_hex(format!("{sha256}:{upload_id}:{complete_body_sha}").as_bytes());
        let complete_url =
            format!("{base_clean}/v1/slices/{sha256}/multipart/{encoded_upload_id}/complete");
        let complete_timeout = multipart_complete_timeout(bytes.len());

        let mut comp_clock_retried = false;
        let mut comp_attempt = 0usize;
        while comp_attempt < UPLOAD_MAX_ATTEMPTS {
            if is_cancelled_opt(cancel_rx.as_deref()) {
                self.spawn_abort_multipart_upload(base_clean, sha256, &upload_id, &encoded_upload_id);
                return UploadAttemptOutcome::Cancelled;
            }
            let (comp_ts, comp_sig, comp_req_offset) =
                self.sign_request_with_offset("multipart_complete", &complete_auth_payload);
            let req_fut = self
                .upload_http
                .post(&complete_url)
                .timeout(complete_timeout)
                .header("Content-Type", "application/json")
                .header("X-Glamour-PubKey", &self.engine.identity.pub_key_hex)
                .header("X-Glamour-Ts", comp_ts.to_string())
                .header("X-Glamour-Sig", comp_sig)
                .body(complete_body.clone())
                .send();
            let resp = tokio::select! {
                biased;
                _ = wait_cancelled_opt(cancel_rx.as_deref_mut()) => {
                    self.spawn_abort_multipart_upload(
                        base_clean,
                        sha256,
                        &upload_id,
                        &encoded_upload_id,
                    );
                    return UploadAttemptOutcome::Cancelled;
                }
                res = req_fut => res,
            };
            match resp {
                Ok(r) if r.status().is_success() => {
                    let parsed = r.json::<UploadSliceResp>().await.ok().and_then(|u| u.entry);
                    eprintln!(
                        "[glamour-sync] published {hero_slug} slice ({:.2} MiB in {total_parts} part(s))",
                        bytes.len() as f64 / (1024.0 * 1024.0)
                    );
                    return UploadAttemptOutcome::Uploaded(parsed);
                }
                Ok(r) if r.status() == reqwest::StatusCode::UNAUTHORIZED
                    && !comp_clock_retried
                    && self.maybe_learn_clock_offset(r.headers(), comp_req_offset) =>
                {
                    comp_clock_retried = true;
                    continue;
                }
                Ok(r) if is_retryable_http_status(r.status())
                    && comp_attempt + 1 < UPLOAD_MAX_ATTEMPTS =>
                {
                    let delay = retry_backoff_duration(comp_attempt, Some(r.headers()));
                    let status = r.status();
                    eprintln!(
                        "[glamour-sync] multipart complete({hero_slug}, {}) HTTP {status}; retrying in {}ms",
                        short_prefix(sha256, 12),
                        delay.as_millis()
                    );
                    if sleep_or_cancel(delay, cancel_rx.as_deref_mut()).await {
                        self.spawn_abort_multipart_upload(
                            base_clean,
                            sha256,
                            &upload_id,
                            &encoded_upload_id,
                        );
                        return UploadAttemptOutcome::Cancelled;
                    }
                    comp_attempt += 1;
                }
                Ok(r) => {
                    let status = r.status();
                    let body = r.text().await.unwrap_or_default();
                    eprintln!(
                        "[glamour-sync] multipart complete({hero_slug}, {}) failed HTTP {status}: {body}",
                        short_prefix(sha256, 12)
                    );
                    self.abort_multipart_upload(base_clean, sha256, &upload_id, &encoded_upload_id)
                        .await;
                    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                        return UploadAttemptOutcome::RateLimited;
                    }
                    return UploadAttemptOutcome::Failed;
                }
                Err(e) if comp_attempt + 1 < UPLOAD_MAX_ATTEMPTS => {
                    let delay = retry_backoff_duration(comp_attempt, None);
                    eprintln!(
                        "[glamour-sync] multipart complete({hero_slug}, {}) transport error ({}); retrying in {}ms",
                        short_prefix(sha256, 12),
                        format_reqwest_error(&e),
                        delay.as_millis()
                    );
                    if sleep_or_cancel(delay, cancel_rx.as_deref_mut()).await {
                        self.spawn_abort_multipart_upload(
                            base_clean,
                            sha256,
                            &upload_id,
                            &encoded_upload_id,
                        );
                        return UploadAttemptOutcome::Cancelled;
                    }
                    comp_attempt += 1;
                }
                Err(e) => {
                    eprintln!(
                        "[glamour-sync] multipart complete({hero_slug}, {}) transport error: {}",
                        short_prefix(sha256, 12),
                        format_reqwest_error(&e)
                    );
                    self.abort_multipart_upload(base_clean, sha256, &upload_id, &encoded_upload_id)
                        .await;
                    return UploadAttemptOutcome::Failed;
                }
            }
        }
        self.abort_multipart_upload(base_clean, sha256, &upload_id, &encoded_upload_id)
            .await;
        UploadAttemptOutcome::Failed
    }

    fn spawn_abort_multipart_upload(
        &self,
        base_clean: &str,
        sha256: &str,
        upload_id: &str,
        encoded_upload_id: &str,
    ) {
        let client = self.clone();
        let base = base_clean.to_string();
        let sha = sha256.to_string();
        let uid = upload_id.to_string();
        let enc_uid = encoded_upload_id.to_string();
        tokio::spawn(async move {
            client
                .abort_multipart_upload(&base, &sha, &uid, &enc_uid)
                .await;
        });
    }

    async fn abort_multipart_upload(
        &self,
        base_clean: &str,
        sha256: &str,
        upload_id: &str,
        encoded_upload_id: &str,
    ) {
        let auth_payload = sha256_hex(format!("{sha256}:{upload_id}").as_bytes());
        let (ts, sig) = self.sign_request("multipart_abort", &auth_payload);
        let _ = self
            .http
            .delete(format!(
                "{base_clean}/v1/slices/{sha256}/multipart/{encoded_upload_id}"
            ))
            .timeout(MULTIPART_ABORT_TIMEOUT)
            .header("X-Glamour-PubKey", &self.engine.identity.pub_key_hex)
            .header("X-Glamour-Ts", ts.to_string())
            .header("X-Glamour-Sig", sig)
            .send()
            .await;
    }

    pub async fn flag_mod(&self, slice_sha256: &str, reason: &str) -> bool {
        self.flag_mod_with_gb(slice_sha256, reason, None).await
    }

    pub async fn flag_mod_with_gb(
        &self,
        slice_sha256: &str,
        reason: &str,
        gb_mod_id: Option<u64>,
    ) -> bool {
        let base_url = self
            .engine
            .effective_server_url()
            .trim_end_matches('/')
            .to_string();
        let mut payload = serde_json::json!({ "sha256": slice_sha256, "reason": reason });
        if let Some(id) = gb_mod_id
            && id > 0
        {
            payload["gbModId"] = serde_json::json!(id);
        }
        let body = payload.to_string();
        let payload_sha = sha256_hex(body.as_bytes());
        let mut clock_retried = false;
        let mut attempt = 0usize;
        while attempt < UPLOAD_MAX_ATTEMPTS {
            let (ts, sig, flag_req_offset) = self.sign_request_with_offset("flag", &payload_sha);
            match self
                .http
                .post(format!("{base_url}/v1/flag"))
                .header("Content-Type", "application/json")
                .header("X-Glamour-PubKey", &self.engine.identity.pub_key_hex)
                .header("X-Glamour-Ts", ts.to_string())
                .header("X-Glamour-Sig", sig)
                .body(body.clone())
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => return true,
                Ok(r) if r.status() == reqwest::StatusCode::UNAUTHORIZED
                    && !clock_retried
                    && self.maybe_learn_clock_offset(r.headers(), flag_req_offset) =>
                {
                    clock_retried = true;
                    continue;
                }
                Ok(r) if is_retryable_http_status(r.status()) && attempt + 1 < UPLOAD_MAX_ATTEMPTS => {
                    let delay = retry_backoff_duration(attempt, Some(r.headers()));
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                }
                Ok(r) => {
                    let status = r.status();
                    let err_body = r.text().await.unwrap_or_default();
                    eprintln!(
                        "[glamour-sync] flag_mod({}, {reason}) failed HTTP {status}: {err_body}",
                        short_prefix(slice_sha256, 12)
                    );
                    return false;
                }
                Err(_e) if attempt + 1 < UPLOAD_MAX_ATTEMPTS => {
                    let delay = retry_backoff_duration(attempt, None);
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                }
                Err(e) => {
                    eprintln!(
                        "[glamour-sync] flag_mod({}, {reason}) transport error: {}",
                        short_prefix(slice_sha256, 12),
                        format_reqwest_error(&e)
                    );
                    return false;
                }
            }
        }
        false
    }

    async fn sync_clock_from_server_health(&self, base_url: &str) {
        let cur_offset = self.clock_offset_secs.load(Ordering::Acquire);
        if let Ok(resp) = self.http.get(format!("{base_url}/health")).send().await {
            let _ = self.maybe_learn_clock_offset(resp.headers(), cur_offset);
        }
    }

    /// Joins `GET /v1/match/:matchId/ws`, broadcasts local shareable mods, listens for peer
    /// `room_state` updates, automatically reconnects on transient WS drops (stopping cleanly on
    /// `4002` replacement), enforces a Pong watchdog against zombie TCP connections, and cancels
    /// in-flight match downloads immediately on session exit.
    pub async fn run_match_session(
        &self,
        match_id: String,
        wait_budget: Duration,
        mut cancel_rx: mpsc::Receiver<()>,
    ) {
        let match_epoch = self.engine.match_epoch();
        let (dl_cancel_tx, dl_cancel_rx) = watch::channel(false);
        {
            let mut g = self
                .active_match_cancel
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *g = Some((match_epoch, dl_cancel_rx.clone()));
        }
        let _dl_cancel_guard = MatchCancelOnDrop {
            tx: dl_cancel_tx,
            active_match_cancel: Arc::clone(&self.active_match_cancel),
            match_epoch,
        };

        let base_url = self
            .engine
            .settings()
            .server_url
            .trim_end_matches('/')
            .to_string();
        let ws_base = if let Some(rest) = base_url.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = base_url.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            base_url.clone()
        };
        let ws_url = format!("{ws_base}/v1/match/{match_id}/ws");
        let join_payload_sha = sha256_hex(match_id.as_bytes());

        // Subscribe to local hero confirmations and loadout publications BEFORE connecting so we
        // never miss an event arriving while a handshake or reconnect is in flight.
        let mut hero_confirmed_rx = self.engine.subscribe_hero_confirmed();
        let mut loadout_updated_rx = self.engine.subscribe_loadout_updated();
        let mut batch_done_rx = self.batch_sync_done_tx.subscribe();
        let mut backoff_secs = 1u64;

        'reconnect: loop {
            let connect_res = tokio::select! {
                _ = cancel_rx.recv() => {
                    return;
                }
                res = tokio::time::timeout(WS_CONNECT_TIMEOUT, connect_ws_happy_eyeballs(&ws_url)) => res,
            };
            let ws_stream = match connect_res {
                Ok(Ok((stream, _))) => {
                    eprintln!("[glamour-sync] match={match_id} connected to {ws_url}");
                    stream
                }
                Ok(Err(e)) => {
                    self.engine.bank.release_match_handshake();
                    eprintln!(
                        "[glamour-sync] match={match_id} WS connect failed ({e}); retrying in {backoff_secs}s"
                    );
                    tokio::select! {
                        _ = cancel_rx.recv() => return,
                        _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                    }
                    backoff_secs = (backoff_secs * 2).min(15);
                    continue 'reconnect;
                }
                Err(_) => {
                    self.engine.bank.release_match_handshake();
                    eprintln!(
                        "[glamour-sync] match={match_id} WS connect timed out after {}s; retrying in {backoff_secs}s",
                        WS_CONNECT_TIMEOUT.as_secs()
                    );
                    tokio::select! {
                        _ = cancel_rx.recv() => return,
                        _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                    }
                    backoff_secs = (backoff_secs * 2).min(15);
                    continue 'reconnect;
                }
            };

            let (mut write, mut read) = ws_stream.split();

            let serialize_join_payload =
                |roster_heroes: Vec<String>, mods: BTreeMap<String, HeroModDescriptor>| {
                    let (ts, sig) = self.sign_request("join", &join_payload_sha);
                    serde_json::json!({
                        "type": "join",
                        "deviceId": self.engine.identity.device_id,
                        "pubKeyHex": self.engine.identity.pub_key_hex,
                        "ts": ts,
                        "sig": sig,
                        "rosterHeroes": roster_heroes,
                        "mods": mods,
                    })
                    .to_string()
                };

            let (init_roster, init_mods) = self.engine.shareable_local_mods();
            let mut sent_visuals = init_mods.values().any(|m| m.has_visuals);
            let mut last_join_sig = sig_from_mods(&init_mods);
            let join_json = serialize_join_payload(init_roster, init_mods);
            eprintln!(
                "[glamour-sync] match={match_id} sending join ({} published mod(s))",
                last_join_sig.len()
            );
            if let Err(e) = write.send(Message::Text(join_json.into())).await {
                eprintln!("[glamour-sync] match={match_id} join send failed: {e}");
                tokio::select! {
                    _ = cancel_rx.recv() => return,
                    _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                }
                backoff_secs = (backoff_secs * 2).min(15);
                continue 'reconnect;
            }
            let mut last_join_sent_at = Instant::now();
            let mut last_confirmed_hero_slug = self.engine.local_hero_slug();
            let mut last_confirmed_hero_sha =
                confirmed_hero_sha(last_confirmed_hero_slug.as_deref(), &last_join_sig);
            let _ = batch_done_rx.borrow_and_update();

            // Wait for first `RoomState` before sending `hero_confirmed` so the server has finished
            // authenticating `join` (AGT-H9).
            let mut joined_ack = false;
            let mut last_sent_hero: Option<String> = None;
            let mut awaiting_pong: Option<Instant> = None;

            let mut ping_tick = tokio::time::interval(WS_PING_INTERVAL);
            ping_tick.tick().await; // skip immediate initial tick
            let mut pong_watchdog_tick = tokio::time::interval(Duration::from_secs(5));
            let mut loadout_dirty = false;
            let mut loadout_flush_tick = tokio::time::interval(WS_JOIN_FLUSH_CHECK_INTERVAL);
            loadout_flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loadout_flush_tick.tick().await; // skip immediate initial tick

            loop {
                let mut check_join_flush = false;
                tokio::select! {
                    biased;
                    _ = cancel_rx.recv() => {
                        let _ = tokio::time::timeout(WS_LEAVE_TIMEOUT, async {
                            let _ = write.send(Message::Text(r#"{"type":"leave"}"#.into())).await;
                            let _ = write.close().await;
                        }).await;
                        return;
                    }
                    _ = ping_tick.tick() => {
                        if write.send(Message::Text(r#"{"type":"ping"}"#.into())).await.is_err() {
                            break;
                        }
                        awaiting_pong.get_or_insert_with(Instant::now);
                    }
                    _ = pong_watchdog_tick.tick() => {
                        if awaiting_pong.is_some_and(|t| t.elapsed() >= WS_PONG_TIMEOUT) {
                            eprintln!(
                                "[glamour-sync] match={match_id} WS pong watchdog timed out after {}s; reconnecting",
                                WS_PONG_TIMEOUT.as_secs()
                            );
                            break;
                        }
                    }
                    upd = loadout_updated_rx.recv() => {
                        match upd {
                            Ok(()) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                                loadout_dirty = true;
                                check_join_flush = true;
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                        }
                    }
                    res = batch_done_rx.changed() => {
                        match res {
                            Ok(()) => {
                                check_join_flush = true;
                            }
                            Err(_) => return,
                        }
                    }
                    _ = loadout_flush_tick.tick(), if loadout_dirty => {
                        check_join_flush = true;
                    }
                    confirmed = hero_confirmed_rx.recv() => {
                        let maybe_slug = match confirmed {
                            Ok(slug) => Some(slug),
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                                self.engine.local_hero_slug()
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                        };
                        if let Some(slug) = maybe_slug {
                            self.prioritize_unpublished_hero_sync(&slug);
                            if joined_ack && last_sent_hero.as_deref() != Some(slug.as_str()) {
                                let confirm_msg = serde_json::json!({
                                    "type": "hero_confirmed",
                                    "heroSlug": slug,
                                });
                                if write
                                    .send(Message::Text(confirm_msg.to_string().into()))
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
                                last_sent_hero = Some(slug);
                            }
                            if loadout_dirty {
                                check_join_flush = true;
                            }
                        }
                    }
                    msg = read.next() => {
                        let frame = match msg {
                            Some(Ok(f)) => f,
                            Some(Err(e)) => {
                                eprintln!("[glamour-sync] match={match_id} WS read error: {e}");
                                break;
                            }
                            None => {
                                eprintln!("[glamour-sync] match={match_id} WS closed by server");
                                break;
                            }
                        };
                        awaiting_pong = None;
                        match frame {
                            Message::Close(Some(close_frame)) => {
                                let code = u16::from(close_frame.code);
                                eprintln!(
                                    "[glamour-sync] match={match_id} WS closed with code={code} reason={:?}",
                                    close_frame.reason
                                );
                                match code {
                                    4002 => {
                                        // Replaced by newer connection for the same deviceId: stop
                                        // reconnecting so two tabs/instances don't infinite-kick!
                                        return;
                                    }
                                    4001 => {
                                        tokio::select! {
                                            biased;
                                            _ = cancel_rx.recv() => return,
                                            _ = self.sync_clock_from_server_health(&base_url) => {}
                                        }
                                        backoff_secs = backoff_secs.max(5);
                                        break;
                                    }
                                    4003 => {
                                        backoff_secs = backoff_secs.max(10);
                                        break;
                                    }
                                    _ => break,
                                }
                            }
                            Message::Close(None) => {
                                eprintln!("[glamour-sync] match={match_id} WS close frame received");
                                break;
                            }
                            Message::Ping(payload) => {
                                if write.send(Message::Pong(payload)).await.is_err() {
                                    break;
                                }
                            }
                            Message::Pong(_) | Message::Binary(_) | Message::Frame(_) => {}
                            Message::Text(txt) => {
                                if let Ok(parsed) = serde_json::from_str::<ServerRoomMsg>(&txt) {
                                    match parsed {
                                        ServerRoomMsg::RoomState { peers, .. } => {
                                            backoff_secs = 1;
                                            joined_ack = true;
                                            if let Some(slug) = self.engine.local_hero_slug()
                                                && last_sent_hero.as_deref() != Some(slug.as_str())
                                            {
                                                self.prioritize_unpublished_hero_sync(&slug);
                                                let confirm_msg = serde_json::json!({
                                                    "type": "hero_confirmed",
                                                    "heroSlug": slug,
                                                });
                                                if write
                                                    .send(Message::Text(confirm_msg.to_string().into()))
                                                    .await
                                                    .is_err()
                                                {
                                                    break;
                                                }
                                                last_sent_hero = Some(slug);
                                            }
                                            let deadline = Instant::now() + wait_budget;
                                            let needed = self
                                                .engine
                                                .process_room_state_for_epoch(
                                                    match_epoch,
                                                    &peers,
                                                    deadline,
                                                );
                                            self.warm_room_blobs(match_epoch, &peers);
                                            if !needed.is_empty() {
                                                let client = self.clone();
                                                let base = base_url.clone();
                                                let cancel = dl_cancel_rx.clone();
                                                tokio::spawn(async move {
                                                    client.fetch_room_mods(base, match_epoch, needed, cancel).await;
                                                });
                                            }
                                        }
                                        ServerRoomMsg::Pong => {}
                                        ServerRoomMsg::Error { message } => {
                                            if message.contains("Must join room") {
                                                eprintln!(
                                                    "[glamour-sync] match={match_id} server rejected frame ('Must join room'); reconnecting"
                                                );
                                                break;
                                            } else {
                                                eprintln!("[glamour-sync] room error: {message}");
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if check_join_flush {
                    let (next_roster, next_mods) = self.engine.shareable_local_mods();
                    let next_sig = sig_from_mods(&next_mods);
                    if next_sig == last_join_sig {
                        loadout_dirty = false;
                    } else {
                        let local_hero = self.engine.local_hero_slug();
                        if local_hero != last_confirmed_hero_slug {
                            last_confirmed_hero_slug = local_hero.clone();
                            last_confirmed_hero_sha =
                                confirmed_hero_sha(local_hero.as_deref(), &last_join_sig);
                        }
                        let next_confirmed_hero_sha =
                            confirmed_hero_sha(local_hero.as_deref(), &next_sig);
                        let confirmed_hero_changed = local_hero.is_some()
                            && next_confirmed_hero_sha != last_confirmed_hero_sha;
                        let has_visuals = next_mods.values().any(|m| m.has_visuals);
                        let batch_depth = self.batch_sync_depth.load(Ordering::SeqCst);
                        if should_flush_join_update(
                            last_join_sent_at.elapsed(),
                            batch_depth,
                            confirmed_hero_changed || (!sent_visuals && has_visuals),
                        ) {
                            let next_join_json = serialize_join_payload(next_roster, next_mods);
                            eprintln!(
                                "[glamour-sync] match={match_id} re-sending join ({} published mod(s))",
                                next_sig.len()
                            );
                            if write
                                .send(Message::Text(next_join_json.into()))
                                .await
                                .is_err()
                            {
                                break;
                            }
                            last_join_sig = next_sig;
                            sent_visuals = has_visuals;
                            last_join_sent_at = Instant::now();
                            last_confirmed_hero_sha = next_confirmed_hero_sha;
                            loadout_dirty = false;
                        } else {
                            loadout_dirty = true;
                        }
                    }
                }
            }

            eprintln!(
                "[glamour-sync] match={match_id} reconnecting WS in {backoff_secs}s..."
            );
            tokio::select! {
                _ = cancel_rx.recv() => return,
                _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
            }
            backoff_secs = (backoff_secs * 2).min(15);
        }
    }

    fn prioritize_unpublished_hero_sync(&self, hero_slug: &str) {
        let shareable = self.engine.active_shareable_loadouts();
        let Some(loadout) = shareable.get(hero_slug) else {
            return;
        };
        if let Some(key) = loadout.slice_key()
            && let Some(published) = self.engine.published_descriptor(&key)
            && (!loadout.requires_split_upload() || published.audio_layer.is_some())
        {
            return;
        }
        let client = self.clone();
        let slug = hero_slug.to_string();
        tokio::spawn(async move {
            client.sync_hero_loadout(&slug).await;
        });
    }

    /// Downloads a slice from an allowlisted URL with strict redirect validation and a hard
    /// `MAX_DIRECT_SLICE_BYTES` (160 MiB) streaming cap before buffering.
    pub async fn download_verified_slice(&self, raw_url: &str) -> Result<Vec<u8>, String> {
        let base_url = self
            .engine
            .settings()
            .server_url
            .trim_end_matches('/')
            .to_string();
        self.download_bounded(raw_url, &base_url, MAX_DIRECT_SLICE_BYTES, None)
            .await
            .map(|(buf, _sha)| buf)
            .map_err(|e| e.to_legacy_string())
    }

    async fn download_bounded(
        &self,
        raw_url: &str,
        configured_server_url: &str,
        max_bytes: usize,
        expected_wire_sha: Option<&str>,
    ) -> Result<(Vec<u8>, String), DownloadFailure> {
        let validated_url = validate_download_url_with_mirrors(
            raw_url,
            configured_server_url,
            &self.loopback_gb_mirrors,
        )
        .map_err(DownloadFailure::UnsafeUrl)?;

        // A failed fetch is terminal for this descriptor in the room. Retry
        // transient failures here, discarding any partial body and digest.
        let mut attempt = 0;
        loop {
            let can_retry = attempt + 1 < FETCH_MAX_ATTEMPTS;
            let delay = match self.transfer_http.get(validated_url.clone()).send().await {
                Ok(resp) if resp.status() == reqwest::StatusCode::PARTIAL_CONTENT => {
                    if !can_retry {
                        return Err(DownloadFailure::HttpStatus(206));
                    }
                    retry_backoff_duration(attempt, None)
                }
                Ok(resp) if !resp.status().is_success() => {
                    if !can_retry || !is_retryable_http_status(resp.status()) {
                        return Err(DownloadFailure::HttpStatus(resp.status().as_u16()));
                    }
                    retry_backoff_duration(attempt, Some(resp.headers()))
                }
                Ok(resp) => match Self::read_download_body(resp, max_bytes).await {
                    Ok((_, sha)) if can_retry && expected_wire_sha.is_some_and(|expected| expected != sha) => {
                        retry_backoff_duration(attempt, None)
                    }
                    Err(DownloadFailure::Transport(_)) if can_retry => retry_backoff_duration(attempt, None),
                    result => return result,
                },
                Err(e) => {
                    let msg = format_reqwest_error(&e);
                    if e.is_redirect() || msg.contains("blocked redirect") {
                        return Err(DownloadFailure::BlockedRedirect(msg));
                    }
                    if !can_retry {
                        return Err(DownloadFailure::Transport(msg));
                    }
                    retry_backoff_duration(attempt, None)
                }
            };
            tokio::time::sleep(delay).await;
            attempt += 1;
        }
    }

    async fn read_download_body(
        mut resp: reqwest::Response,
        max_bytes: usize,
    ) -> Result<(Vec<u8>, String), DownloadFailure> {
        if resp
            .content_length()
            .is_some_and(|len| len > max_bytes as u64)
        {
            return Err(DownloadFailure::Oversized);
        }
        let mut buf = Vec::new();
        let mut hasher = Sha256::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| DownloadFailure::Transport(format_reqwest_error(&e)))?
        {
            if buf.len().saturating_add(chunk.len()) > max_bytes {
                return Err(DownloadFailure::Oversized);
            }
            hasher.update(&chunk);
            buf.extend_from_slice(&chunk);
        }
        let sha = to_hex(&hasher.finalize());
        Ok((buf, sha))
    }

    fn derived_slice_pointer_path(&self, expected_sha: &str, hero_slug: &str) -> Option<PathBuf> {
        if !is_valid_sha256(expected_sha)
            || hero_slug.is_empty()
            || !hero_slug
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
        {
            return None;
        }
        Some(
            self.engine
                .cache_dir
                .join("derived")
                .join(format!("{expected_sha}_{hero_slug}.sha256")),
        )
    }

    async fn store_derived_slice_pointer(
        &self,
        expected_sha: &str,
        hero_slug: &str,
        sliced_sha: &str,
    ) {
        if !is_valid_sha256(sliced_sha) {
            return;
        }
        let Some(pointer_path) = self.derived_slice_pointer_path(expected_sha, hero_slug) else {
            return;
        };
        if let Some(parent) = pointer_path.parent() {
            let _ = tokio::fs::create_dir_all(parent).await;
        }
        let seq = DERIVED_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = pointer_path.with_file_name(format!(
            "{expected_sha}_{hero_slug}.sha256.tmp.{}.{seq}",
            std::process::id()
        ));
        if tokio::fs::write(&tmp, sliced_sha.as_bytes()).await.is_ok() {
            if tokio::fs::rename(&tmp, &pointer_path).await.is_err() {
                let _ = tokio::fs::remove_file(&tmp).await;
            }
        } else {
            let _ = tokio::fs::remove_file(&tmp).await;
        }
    }

    async fn apply_peer_mod_blocking(
        &self,
        req_epoch: u64,
        peer_id: Option<String>,
        descriptor_sha: String,
        hero_slug: String,
        applied_sha: String,
        vpk_bytes: Vec<u8>,
    ) -> Result<bool, PeerDownloadError> {
        let engine = Arc::clone(&self.engine);
        tokio::task::spawn_blocking(move || {
            engine.apply_downloaded_peer_mod_for_epoch(
                req_epoch,
                peer_id.as_deref(),
                Some(&descriptor_sha),
                &hero_slug,
                &applied_sha,
                &vpk_bytes,
            )
        })
        .await
        .map_err(|_| PeerDownloadError::EngineRejected)?
        .map_err(|_| PeerDownloadError::EngineRejected)
    }

    async fn try_apply_from_local_cache(
        &self,
        req_epoch: u64,
        peer_id: Option<&str>,
        expected_sha: &str,
        hero_slug: &str,
    ) -> Option<Result<PeerFetchOutcome, PeerDownloadError>> {
        let client = self.clone();
        let peer = peer_id.map(str::to_owned);
        let descriptor = expected_sha.to_owned();
        let slug = hero_slug.to_owned();
        tokio::task::spawn_blocking(move || {
            let apply = |sha: &str, source| {
                let path = client.engine.cached_blob_path(sha);
                if !path.is_file() {
                    return None;
                }
                let Some(result) = client.engine.apply_cached_peer(
                    req_epoch, peer.as_deref(), &descriptor, &slug, sha,
                ) else {
                    evict_if_corrupt(&path, sha);
                    return None;
                };
                Some(match result {
                    Ok(true) => Ok(PeerFetchOutcome {
                        source, applied_sha256: sha.to_owned(), archive_entry: None,
                    }),
                    _ => Err(PeerDownloadError::EngineRejected),
                })
            };
            if let Some(outcome) = apply(&descriptor, PeerFetchSource::LocalCache) {
                return Some(outcome);
            }
            let pointer = client.derived_slice_pointer_path(&descriptor, &slug)?;
            let raw = std::fs::read_to_string(&pointer).ok()?;
            let Some(sha) = normalize_sha256(&raw) else {
                let _ = std::fs::remove_file(pointer);
                return None;
            };
            let result = apply(&sha, PeerFetchSource::LocalDerivedCache);
            if result.is_none() && matches!(client.engine.cached_blob_path(&sha).try_exists(), Ok(false)) {
                let _ = std::fs::remove_file(pointer);
            }
            result
        }).await.unwrap_or(Some(Err(PeerDownloadError::EngineRejected)))
    }

    fn warm_room_blobs(&self, epoch: u64, peers: &[PeerStateWire]) -> Option<tokio::task::JoinHandle<usize>> {
        let client = self.clone();
        let candidates: Vec<_> = peers.iter()
            .filter(|p| p.confirmed_hero.is_none() && p.device_id != self.engine.identity.device_id)
            .flat_map(|p| p.mods.iter())
            .filter_map(|(slug, d)| Some((slug.clone(), normalize_sha256(&d.slice_sha256)?)))
            .collect();
        if candidates.is_empty() {
            return None;
        }
        Some(tokio::task::spawn_blocking(move || {
            let mut attempted = 0;
            for (slug, hash) in candidates {
                if client.engine.match_epoch() != epoch {
                    break;
                }
                let sha = if client.engine.cached_blob_path(&hash).is_file() {
                    hash
                } else if let Some(derived) = client.derived_slice_pointer_path(&hash, &slug)
                    .and_then(|p| std::fs::read_to_string(p).ok())
                    .and_then(|raw| normalize_sha256(&raw))
                {
                    derived
                } else {
                    continue;
                };
                let key = format!("warm-{slug}-{sha}");
                if !client.prefetch_inflight.lock().unwrap().insert(key.clone()) {
                    continue;
                }
                let _guard = PrefetchKeyGuard { set: client.prefetch_inflight.clone(), key };
                client.engine.warm_cached_peer(&slug, &sha);
                attempted += 1;
            }
            attempted
        }))
    }

    /// Roster and trust changes use the same priority queue as room updates.
    pub(crate) async fn fetch_peer_updates(&self, peers: Vec<(String, HeroModDescriptor)>) {
        let epoch = self.engine.match_epoch();
        let pending = peers.into_iter().filter_map(|(slug, desc)| {
            let peer = self.engine.peer_id_for_hero_hash(&slug, &desc.slice_sha256)?;
            Some((slug, peer, desc))
        }).collect();
        let cancel = self.active_match_cancel.lock().unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|(ep, _)| *ep == epoch)
            .map(|(_, rx)| rx.clone());
        let (_keep_alive, fallback) = watch::channel(false);
        let base = self.engine.effective_server_url().trim_end_matches('/').to_string();
        self.fetch_room_mods(base, epoch, pending, cancel.unwrap_or(fallback)).await;
    }

    pub async fn fetch_and_apply_peer_mod_default(&self, hero_slug: &str, desc: &HeroModDescriptor) {
        self.fetch_peer_updates(vec![(hero_slug.to_string(), desc.clone())]).await;
    }

    // Keep the backlog here instead of racing every hero onto the FIFO
    // semaphore. This lets a blocked game read jump ahead of background packs.
    async fn fetch_room_mods(
        &self,
        base: String,
        epoch: u64,
        mut pending: Vec<(String, String, HeroModDescriptor)>,
        cancel: watch::Receiver<bool>,
    ) {
        // A separate sound pack can take longer than the entire model read
        // deadline. Return the worker to the skin queue as soon as the primary
        // finishes, even on failure. Recheck policy when its audio gets a turn.
        let mut audio = Vec::new();
        let mut active = futures_util::stream::FuturesUnordered::new();
        loop {
            while active.len() < MAX_CONCURRENT_PEER_DOWNLOADS {
                if *cancel.borrow() || self.engine.match_epoch() != epoch {
                    return;
                }
                let (job, stage) = if let Some(job) = self.engine.next_peer_download(&mut pending) {
                    (job, FetchStage::Primary)
                } else if let Some(job) = self.engine.next_peer_download(&mut audio) {
                    (job, FetchStage::AudioLayer)
                } else {
                    break;
                };
                let cancel = cancel.clone();
                let base = &base;
                active.push(async move {
                    self.fetch_and_apply_peer_mod_cancellable(base, epoch, &job, stage, cancel).await;
                    (stage == FetchStage::Primary && job.2.audio_layer.is_some()
                        && self.engine.peer_fetch_plan(epoch, Some(&job.1), &job.0, &job.2).need_audio_layer)
                        .then_some(job)
                });
            }
            match active.next().await {
                Some(Some(job)) => audio.push(job),
                Some(None) => {}
                None => break,
            }
        }
    }

    async fn fetch_and_apply_peer_mod_cancellable(
        &self,
        base_url: &str,
        req_epoch: u64,
        job: &(String, String, HeroModDescriptor),
        stage: FetchStage,
        mut cancel_watch: watch::Receiver<bool>,
    ) {
        let (hero_slug, peer_id, desc) = job;
        if *cancel_watch.borrow() {
            return;
        }
        let dl_started = Instant::now();
        tokio::select! {
            _ = async {
                while cancel_watch.changed().await.is_ok() {
                    if *cancel_watch.borrow() {
                        break;
                    }
                }
            } => {}
            res = self.fetch_and_apply_peer_mod_scoped(
                base_url,
                req_epoch,
                Some(peer_id),
                hero_slug,
                desc,
                stage,
            ) => {
                match res {
                    Ok(outcome) => {
                        eprintln!(
                            "[glamour-dl] ok hero={hero_slug} peer={} sha={} source={:?} elapsed_ms={}",
                            short_prefix(peer_id, 6),
                            short_prefix(&outcome.applied_sha256, 8),
                            outcome.source,
                            dl_started.elapsed().as_millis()
                        );
                    }
                    Err(e) => {
                        eprintln!(
                            "[glamour-dl] failed hero={hero_slug} peer={} sha={} elapsed_ms={} err={e}",
                            short_prefix(peer_id, 6),
                            short_prefix(&desc.slice_sha256, 8),
                            dl_started.elapsed().as_millis()
                        );
                    }
                }
            }
        }
    }

    /// Safe non-mounting background blob pre-download triggered when Deadlock reads `hero_slug`'s
    /// `.vmdl_c` during `Map: "start"` while an unconfirmed remote peer has a policy-allowed mod
    /// for that hero. Strictly validates and caches the blob on disk WITHOUT mounting it onto the
    /// unconfirmed hero and WITHOUT blocking `read_chunk`.
    pub async fn prefetch_unconfirmed_hero_mods(&self, hero_slug: &str) {
        let candidates = self.engine.unconfirmed_peer_mods_for_hero(hero_slug);
        if candidates.is_empty() {
            return;
        }
        let base_url = self
            .engine
            .effective_server_url()
            .trim_end_matches('/')
            .to_string();
        for (req_epoch, peer_id, desc) in candidates {
            let Some(expected_sha) = normalize_sha256(&desc.slice_sha256) else {
                continue;
            };
            {
                let mut inflight = self
                    .prefetch_inflight
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if !inflight.insert(expected_sha.clone()) {
                    continue;
                }
            }
            let cancel_watch = {
                let g = self
                    .active_match_cancel
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                match g.as_ref() {
                    Some((ep, rx)) if *ep == req_epoch => Some(rx.clone()),
                    _ => None,
                }
            };
            let client = self.clone();
            let base = base_url.clone();
            let slug = hero_slug.to_string();
            tokio::spawn(async move {
                let _guard = PrefetchKeyGuard {
                    set: Arc::clone(&client.prefetch_inflight),
                    key: expected_sha.clone(),
                };
                if let Some(mut cancel_rx) = cancel_watch {
                    tokio::select! {
                        biased;
                        _ = wait_cancelled(&mut cancel_rx) => {}
                        _ = client.prefetch_single_blob_only(&base, req_epoch, &peer_id, &slug, &expected_sha, &desc) => {}
                    }
                } else {
                    client
                        .prefetch_single_blob_only(
                            &base,
                            req_epoch,
                            &peer_id,
                            &slug,
                            &expected_sha,
                            &desc,
                        )
                        .await;
                }
            });
        }
    }

    async fn prefetch_single_blob_only(
        &self,
        base_clean: &str,
        req_epoch: u64,
        peer_id: &str,
        hero_slug: &str,
        expected_sha: &str,
        desc: &HeroModDescriptor,
    ) {
        let Ok(_permit) = self.download_sem.acquire().await else {
            return;
        };
        if self.engine.match_epoch() != req_epoch
            || self.engine.cached_blob_path(expected_sha).exists()
        {
            return;
        }
        let r2_url = format!("{base_clean}/v1/slices/{expected_sha}");
        let primary_url = match desc
            .download_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(u) if u.starts_with("http://") || u.starts_with("https://") => u.to_string(),
            Some(rel) if rel.starts_with('/') => format!("{base_clean}{rel}"),
            Some(other) => other.to_string(),
            None if desc.source == "gamebanana" && desc.gb_file_id.is_some_and(|id| id > 0) => {
                format!("https://gamebanana.com/dl/{}", desc.gb_file_id.unwrap())
            }
            None => r2_url.clone(),
        };
        let Ok(validated_primary) = validate_download_url_with_mirrors(
            &primary_url,
            base_clean,
            &self.loopback_gb_mirrors,
        ) else {
            return;
        };

        let primary_is_gb = self.is_gamebanana_url(&validated_primary);
        let primary_has_audio = desc.has_audio && desc.audio_layer.is_none();
        let resolved_vpk: Option<(Vec<u8>, String)> = if !primary_is_gb {
            if !self.engine.is_r2_allowed_for_descriptor(
                Some(peer_id),
                desc.has_visuals,
                primary_has_audio,
            ) {
                return;
            }
            self.download_and_decode_r2_bytes_only(&primary_url, base_clean, expected_sha)
                .await
        } else {
            let from_gb = match self
                .download_bounded(&primary_url, base_clean, MAX_GB_ARCHIVE_BYTES, None)
                .await
            {
                Ok((raw_bytes, _)) => {
                    let catalog = Arc::clone(&self.engine.catalog);
                    let hero = hero_slug.to_string();
                    let exp = expected_sha.to_string();
                    tokio::task::spawn_blocking(move || {
                        extract_hero_slice_from_payload(
                            &raw_bytes,
                            &catalog,
                            &hero,
                            Some(&exp),
                            &ArchiveLimits::default(),
                        )
                    })
                    .await
                    .ok()
                    .and_then(|r| r.ok())
                    .filter(|resolved| resolved.hash_match.is_some())
                    .map(|resolved| (resolved.vpk_bytes, resolved.vpk_sha256))
                }
                Err(_) => None,
            };
            if from_gb.is_some() {
                from_gb
            } else if primary_url != r2_url
                && self.engine.is_r2_fully_allowed_for_descriptor(
                    Some(peer_id),
                    desc.has_visuals,
                    primary_has_audio,
                )
            {
                self.download_and_decode_r2_bytes_only(&r2_url, base_clean, expected_sha)
                    .await
            } else {
                None
            }
        };

        let Some((vpk_bytes, applied_sha)) = resolved_vpk else {
            return;
        };
        if self.engine.match_epoch() != req_epoch {
            return;
        }
        let engine = Arc::clone(&self.engine);
        let slug = hero_slug.to_string();
        let sha_for_check = applied_sha.clone();
        let cached_ok = tokio::task::spawn_blocking(move || {
            engine.validate_and_cache_peer_blob_only(&slug, &sha_for_check, &vpk_bytes)
        })
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or(false);
        if cached_ok && applied_sha != expected_sha {
            self.store_derived_slice_pointer(expected_sha, hero_slug, &applied_sha)
                .await;
        }
    }

    async fn download_and_decode_r2_bytes_only(
        &self,
        url: &str,
        base_clean: &str,
        expected_sha: &str,
    ) -> Option<(Vec<u8>, String)> {
        let (wire_bytes, wire_sha) = self
            .download_bounded(url, base_clean, MAX_DIRECT_SLICE_BYTES, Some(expected_sha))
            .await
            .ok()?;
        if wire_sha != expected_sha {
            return None;
        }
        match detect_payload_format(&wire_bytes) {
            PayloadFormat::Vpk => Some((wire_bytes, expected_sha.to_string())),
            PayloadFormat::SyncBundle => {
                let decoded = tokio::task::spawn_blocking(move || {
                    decode_sync_bundle(&wire_bytes, MAX_DIRECT_SLICE_BYTES)
                })
                .await
                .ok()?
                .ok()?;
                if detect_payload_format(&decoded) != PayloadFormat::Vpk {
                    return None;
                }
                let decoded_sha = sha256_hex(&decoded);
                Some((decoded, decoded_sha))
            }
            _ => None,
        }
    }

    /// Ordered source resolution, archive extraction/slicing, validation, and policy-gated R2
    /// fallback for a peer mod descriptor. Exposed for integration testing and structured diagnostics.
    pub async fn fetch_and_apply_peer_mod_result(
        &self,
        base_url: &str,
        hero_slug: &str,
        desc: &HeroModDescriptor,
    ) -> Result<PeerFetchOutcome, PeerDownloadError> {
        let req_epoch = self.engine.match_epoch();
        let peer_id = self
            .engine
            .peer_id_for_hero_hash(hero_slug, &desc.slice_sha256);
        self.fetch_and_apply_peer_mod_scoped(
            base_url,
            req_epoch,
            peer_id.as_deref(),
            hero_slug,
            desc,
            FetchStage::Both,
        )
        .await
    }

    async fn fetch_and_apply_peer_mod_scoped(
        &self,
        base_url: &str,
        req_epoch: u64,
        peer_id: Option<&str>,
        hero_slug: &str,
        desc: &HeroModDescriptor,
        stage: FetchStage,
    ) -> Result<PeerFetchOutcome, PeerDownloadError> {
        let Some(expected_sha) = normalize_sha256(&desc.slice_sha256) else {
            self.engine.mark_peer_download_failed_for_epoch(
                req_epoch,
                peer_id,
                Some(&desc.slice_sha256),
                hero_slug,
                "Blocked: Hash Mismatch",
            );
            return Err(PeerDownloadError::InvalidHash(desc.slice_sha256.clone()));
        };

        let Some(ref audio_layer) = desc.audio_layer else {
            return self
                .fetch_and_apply_primary_slice_scoped(
                    base_url,
                    req_epoch,
                    peer_id,
                    hero_slug,
                    desc,
                    &expected_sha,
                    false,
                )
                .await;
        };

        let plan = self
            .engine
            .peer_fetch_plan(req_epoch, peer_id, hero_slug, desc);
        let mut primary_res: Option<Result<PeerFetchOutcome, PeerDownloadError>> = None;
        if stage != FetchStage::AudioLayer && plan.need_primary {
            primary_res = Some(
                self.fetch_and_apply_primary_slice_scoped(
                    base_url,
                    req_epoch,
                    peer_id,
                    hero_slug,
                    desc,
                    &expected_sha,
                    true,
                )
                .await,
            );
        }

        if stage != FetchStage::Primary
            && self.engine.peer_fetch_plan(req_epoch, peer_id, hero_slug, desc).need_audio_layer
        {
            let audio_res = self
                .fetch_and_apply_audio_layer_scoped(
                    base_url,
                    req_epoch,
                    peer_id,
                    hero_slug,
                    &expected_sha,
                    audio_layer,
                )
                .await;
            if primary_res.is_none() {
                return audio_res;
            }
            if let Err(ref e) = audio_res {
                eprintln!(
                    "[glamour-dl] decoupled audio_layer failed hero={hero_slug} sha={} err={e}",
                    short_prefix(&audio_layer.slice_sha256, 8)
                );
            }
        }

        match primary_res {
            Some(res) => res,
            None => Ok(PeerFetchOutcome {
                source: PeerFetchSource::LocalCache,
                applied_sha256: expected_sha,
                archive_entry: None,
            }),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_and_apply_primary_slice_scoped(
        &self,
        base_url: &str,
        req_epoch: u64,
        peer_id: Option<&str>,
        hero_slug: &str,
        desc: &HeroModDescriptor,
        expected_sha: &str,
        has_decoupled_audio_layer: bool,
    ) -> Result<PeerFetchOutcome, PeerDownloadError> {
        let expected_sha = expected_sha.to_string();
        // Deduplicate concurrent downloads for the exact same (match_epoch, hero_slug, sha256, peer_id) (AGT-C2).
        let dedup_key = (
            req_epoch,
            hero_slug.to_string(),
            expected_sha.clone(),
            peer_id.map(str::to_string),
        );
        let _dl_guard = {
            let mut g = self
                .in_flight_downloads
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !g.insert(dedup_key.clone()) {
                return Err(PeerDownloadError::Unavailable(
                    "download already in flight".into(),
                ));
            }
            InFlightKeyGuard {
                set: Arc::clone(&self.in_flight_downloads),
                key: Some(dedup_key),
            }
        };

        // Bound concurrent peer downloads so 6+ simultaneous heavy slices never saturate RAM/bandwidth.
        let _sem_permit = self
            .download_sem
            .acquire()
            .await
            .map_err(|_| PeerDownloadError::Unavailable("download semaphore closed".into()))?;

        if self.engine.match_epoch() != req_epoch {
            return Err(PeerDownloadError::Unavailable("match epoch changed".into()));
        }

        if let Some(cached_outcome) = self
            .try_apply_from_local_cache(req_epoch, peer_id, &expected_sha, hero_slug)
            .await
        {
            return cached_outcome;
        }

        let base_clean = base_url.trim_end_matches('/');
        let r2_url = format!("{base_clean}/v1/slices/{expected_sha}");
        let primary_url = match desc
            .download_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(u) if u.starts_with("http://") || u.starts_with("https://") => u.to_string(),
            Some(rel) if rel.starts_with('/') => format!("{base_clean}{rel}"),
            Some(other) => other.to_string(),
            None if desc.source == "gamebanana" && desc.gb_file_id.is_some_and(|id| id > 0) => {
                format!("https://gamebanana.com/dl/{}", desc.gb_file_id.unwrap())
            }
            None => r2_url.clone(),
        };

        let validated_primary = match validate_download_url_with_mirrors(
            &primary_url,
            base_clean,
            &self.loopback_gb_mirrors,
        ) {
            Ok(url) => url,
            Err(reason) => {
                self.engine.mark_peer_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(&expected_sha),
                    hero_slug,
                    "Blocked: Unsafe URL",
                );
                return Err(PeerDownloadError::UnsafeUrl(reason));
            }
        };

        let primary_is_gb = self.is_gamebanana_url(&validated_primary);
        let primary_has_audio = desc.has_audio && !has_decoupled_audio_layer;
        if !primary_is_gb {
            if !self.engine.is_r2_allowed_for_descriptor(
                peer_id,
                desc.has_visuals,
                primary_has_audio,
            ) {
                let status = if self.engine.settings().streamer_sfw_only {
                    "Blocked: Streamer SFW"
                } else {
                    "Blocked: Unverified Upload"
                };
                self.engine.mark_peer_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(&expected_sha),
                    hero_slug,
                    status,
                );
                return Err(PeerDownloadError::Unavailable(status.into()));
            }
            return self
                .fetch_direct_r2_slice(
                    &primary_url,
                    base_clean,
                    req_epoch,
                    peer_id,
                    hero_slug,
                    &expected_sha,
                    PeerFetchSource::DirectR2,
                )
                .await;
        }

        // Primary source is GameBanana (direct `.vpk` or `.zip` archive).
        let primary_failure = match self
            .download_bounded(&primary_url, base_clean, MAX_GB_ARCHIVE_BYTES, None)
            .await
        {
            Ok((raw_bytes, _raw_sha)) => {
                let catalog = Arc::clone(&self.engine.catalog);
                let hero = hero_slug.to_string();
                let exp = expected_sha.clone();
                let extracted = tokio::task::spawn_blocking(move || {
                    extract_hero_slice_from_payload(
                        &raw_bytes,
                        &catalog,
                        &hero,
                        Some(&exp),
                        &ArchiveLimits::default(),
                    )
                })
                .await;

                match extracted {
                    Ok(Ok(resolved)) => {
                        if resolved.hash_match.is_some() {
                            let applied_sha = resolved.vpk_sha256.clone();
                            let source = match resolved.source_format {
                                PayloadFormat::Zip => PeerFetchSource::GameBananaZip,
                                _ => PeerFetchSource::GameBananaDirectVpk,
                            };
                            return match self
                                .apply_peer_mod_blocking(
                                    req_epoch,
                                    peer_id.map(str::to_string),
                                    expected_sha.clone(),
                                    hero_slug.to_string(),
                                    applied_sha.clone(),
                                    resolved.vpk_bytes,
                                )
                                .await
                            {
                                Ok(true) => {
                                    if applied_sha != expected_sha {
                                        self.store_derived_slice_pointer(
                                            &expected_sha,
                                            hero_slug,
                                            &applied_sha,
                                        )
                                        .await;
                                    }
                                    Ok(PeerFetchOutcome {
                                        source,
                                        applied_sha256: applied_sha,
                                        archive_entry: resolved.selected_archive_entry,
                                    })
                                }
                                _ => Err(PeerDownloadError::EngineRejected),
                            };
                        }
                        PrimaryGbFailure::HashMismatch
                    }
                    Ok(Err(arch_err)) if arch_err.is_hard_security_rejection() => {
                        let msg = arch_err.to_string();
                        self.engine.mark_peer_download_failed_for_epoch(
                            req_epoch,
                            peer_id,
                            Some(&expected_sha),
                            hero_slug,
                            "Blocked: Unsafe Archive",
                        );
                        return Err(PeerDownloadError::UnsafeArchive(msg));
                    }
                    Ok(Err(arch_err)) => match arch_err {
                        gb_archive::ArchiveError::OversizedPayload { .. }
                        | gb_archive::ArchiveError::SlicedVpkOversized { .. } => {
                            PrimaryGbFailure::Oversized
                        }
                        other => PrimaryGbFailure::Unavailable(other.to_string()),
                    },
                    Err(join_err) => {
                        PrimaryGbFailure::Unavailable(format!("archive worker failed: {join_err}"))
                    }
                }
            }
            Err(DownloadFailure::UnsafeUrl(reason)) => {
                self.engine.mark_peer_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(&expected_sha),
                    hero_slug,
                    "Blocked: Unsafe URL",
                );
                return Err(PeerDownloadError::UnsafeUrl(reason));
            }
            Err(DownloadFailure::BlockedRedirect(reason)) => {
                self.engine.mark_peer_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(&expected_sha),
                    hero_slug,
                    "Blocked: Unsafe URL",
                );
                return Err(PeerDownloadError::BlockedRedirect(reason));
            }
            Err(DownloadFailure::Oversized) => PrimaryGbFailure::Oversized,
            Err(DownloadFailure::HttpStatus(code)) => {
                PrimaryGbFailure::Unavailable(format!("GameBanana HTTP {code}"))
            }
            Err(DownloadFailure::Transport(msg)) => PrimaryGbFailure::Unavailable(msg),
        };

        // SRV-C2 client defense: ONLY fall back from a failed GameBanana download to R2 when
        // current safety/trust policy allows R2 uploads for this peer & layer!
        if primary_url != r2_url
            && self.engine.is_r2_allowed_for_descriptor(
                peer_id,
                desc.has_visuals,
                primary_has_audio,
            )
        {
            eprintln!(
                "[glamour-sync] GameBanana download failed for {hero_slug} ({primary_failure:?}); trying R2 fallback {r2_url}"
            );
            match self
                .download_bounded(&r2_url, base_clean, MAX_DIRECT_SLICE_BYTES, Some(&expected_sha))
                .await
            {
                Ok((r2_bytes, r2_sha)) => {
                    self.engine.downgrade_peer_descriptor_to_r2(
                        req_epoch,
                        peer_id,
                        &expected_sha,
                        hero_slug,
                    );
                    return self
                        .verify_decode_and_apply_r2_slice(
                            req_epoch,
                            peer_id,
                            hero_slug,
                            &expected_sha,
                            r2_bytes,
                            &r2_sha,
                            PeerFetchSource::R2FallbackAfterGameBanana,
                        )
                        .await;
                }
                Err(DownloadFailure::Oversized) => {
                    self.engine.mark_peer_download_failed_for_epoch(
                        req_epoch,
                        peer_id,
                        Some(&expected_sha),
                        hero_slug,
                        "Blocked: Oversized",
                    );
                    return Err(PeerDownloadError::Oversized);
                }
                Err(DownloadFailure::BlockedRedirect(reason)) => {
                    self.engine.mark_peer_download_failed_for_epoch(
                        req_epoch,
                        peer_id,
                        Some(&expected_sha),
                        hero_slug,
                        "Blocked: Unsafe URL",
                    );
                    return Err(PeerDownloadError::BlockedRedirect(reason));
                }
                Err(_) => {}
            }
        }

        match primary_failure {
            PrimaryGbFailure::HashMismatch => {
                self.engine.mark_peer_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(&expected_sha),
                    hero_slug,
                    "Blocked: Hash Mismatch",
                );
                Err(PeerDownloadError::HashMismatch)
            }
            PrimaryGbFailure::Oversized => {
                self.engine.mark_peer_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(&expected_sha),
                    hero_slug,
                    "Blocked: Oversized",
                );
                Err(PeerDownloadError::Oversized)
            }
            PrimaryGbFailure::Unavailable(reason) => {
                self.engine.mark_peer_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(&expected_sha),
                    hero_slug,
                    "Vanilla fallback",
                );
                Err(PeerDownloadError::Unavailable(reason))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_direct_r2_slice(
        &self,
        url: &str,
        base_clean: &str,
        req_epoch: u64,
        peer_id: Option<&str>,
        hero_slug: &str,
        expected_sha: &str,
        source: PeerFetchSource,
    ) -> Result<PeerFetchOutcome, PeerDownloadError> {
        let (buf, actual_sha) = match self
            .download_bounded(url, base_clean, MAX_DIRECT_SLICE_BYTES, Some(expected_sha))
            .await
        {
            Ok(b) => b,
            Err(DownloadFailure::Oversized) => {
                self.engine.mark_peer_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(expected_sha),
                    hero_slug,
                    "Blocked: Oversized",
                );
                return Err(PeerDownloadError::Oversized);
            }
            Err(DownloadFailure::UnsafeUrl(reason)) => {
                self.engine.mark_peer_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(expected_sha),
                    hero_slug,
                    "Blocked: Unsafe URL",
                );
                return Err(PeerDownloadError::UnsafeUrl(reason));
            }
            Err(DownloadFailure::BlockedRedirect(reason)) => {
                self.engine.mark_peer_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(expected_sha),
                    hero_slug,
                    "Blocked: Unsafe URL",
                );
                return Err(PeerDownloadError::BlockedRedirect(reason));
            }
            Err(DownloadFailure::HttpStatus(code)) => {
                self.engine.mark_peer_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(expected_sha),
                    hero_slug,
                    "Vanilla fallback",
                );
                return Err(PeerDownloadError::Unavailable(format!("HTTP {code}")));
            }
            Err(DownloadFailure::Transport(msg)) => {
                self.engine.mark_peer_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(expected_sha),
                    hero_slug,
                    "Vanilla fallback",
                );
                return Err(PeerDownloadError::Unavailable(msg));
            }
        };

        self.verify_decode_and_apply_r2_slice(
            req_epoch,
            peer_id,
            hero_slug,
            expected_sha,
            buf,
            &actual_sha,
            source,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn verify_decode_and_apply_r2_slice(
        &self,
        req_epoch: u64,
        peer_id: Option<&str>,
        hero_slug: &str,
        expected_sha: &str,
        wire_bytes: Vec<u8>,
        wire_sha_actual: &str,
        source: PeerFetchSource,
    ) -> Result<PeerFetchOutcome, PeerDownloadError> {
        let format = detect_payload_format(&wire_bytes);
        if !matches!(format, PayloadFormat::Vpk | PayloadFormat::SyncBundle) {
            self.engine.mark_peer_download_failed_for_epoch(
                req_epoch,
                peer_id,
                Some(expected_sha),
                hero_slug,
                "Blocked: Corrupt VPK",
            );
            return Err(PeerDownloadError::CorruptVpk(
                "slice payload is neither a VPK v2 archive nor a SYNC v1 bundle".into(),
            ));
        }

        // Verify exact cryptographic wire SHA-256 (computed while streaming) BEFORE decompressing!
        if wire_sha_actual != expected_sha {
            self.engine.mark_peer_download_failed_for_epoch(
                req_epoch,
                peer_id,
                Some(expected_sha),
                hero_slug,
                "Blocked: Hash Mismatch",
            );
            return Err(PeerDownloadError::HashMismatch);
        }

        let (vpk_bytes, applied_sha) = match format {
            PayloadFormat::Vpk => (wire_bytes, expected_sha.to_string()),
            PayloadFormat::SyncBundle => {
                let decoded = tokio::task::spawn_blocking(move || {
                    decode_sync_bundle(&wire_bytes, MAX_DIRECT_SLICE_BYTES)
                })
                .await
                .map_err(|e| {
                    self.engine.mark_peer_download_failed_for_epoch(
                        req_epoch,
                        peer_id,
                        Some(expected_sha),
                        hero_slug,
                        "Blocked: Corrupt VPK",
                    );
                    PeerDownloadError::CorruptVpk(format!("SYNC decode worker failed: {e}"))
                })?
                .map_err(|e| {
                    self.engine.mark_peer_download_failed_for_epoch(
                        req_epoch,
                        peer_id,
                        Some(expected_sha),
                        hero_slug,
                        "Blocked: Corrupt VPK",
                    );
                    PeerDownloadError::CorruptVpk(e.to_string())
                })?;

                if detect_payload_format(&decoded) != PayloadFormat::Vpk {
                    self.engine.mark_peer_download_failed_for_epoch(
                        req_epoch,
                        peer_id,
                        Some(expected_sha),
                        hero_slug,
                        "Blocked: Corrupt VPK",
                    );
                    return Err(PeerDownloadError::CorruptVpk(
                        "decoded SYNC bundle payload is not a valid VPK v2 archive".into(),
                    ));
                }
                let decoded_sha = sha256_hex(&decoded);
                (decoded, decoded_sha)
            }
            _ => unreachable!(),
        };

        match self
            .apply_peer_mod_blocking(
                req_epoch,
                peer_id.map(str::to_string),
                expected_sha.to_string(),
                hero_slug.to_string(),
                applied_sha.clone(),
                vpk_bytes,
            )
            .await
        {
            Ok(true) => {
                if applied_sha != expected_sha {
                    self.store_derived_slice_pointer(expected_sha, hero_slug, &applied_sha)
                        .await;
                }
                Ok(PeerFetchOutcome {
                    source,
                    applied_sha256: applied_sha,
                    archive_entry: None,
                })
            }
            _ => Err(PeerDownloadError::EngineRejected),
        }
    }

    async fn apply_peer_audio_layer_blocking(
        &self,
        req_epoch: u64,
        peer_id: Option<String>,
        descriptor_sha: String,
        hero_slug: String,
        wire_audio_sha: String,
        (applied_audio_sha, vpk_bytes): (String, Vec<u8>),
    ) -> Result<bool, PeerDownloadError> {
        let engine = Arc::clone(&self.engine);
        tokio::task::spawn_blocking(move || {
            engine.apply_downloaded_peer_audio_layer_inner(
                Some(req_epoch),
                peer_id.as_deref(),
                Some(&descriptor_sha),
                &hero_slug,
                &wire_audio_sha,
                &applied_audio_sha,
                &vpk_bytes,
            )
        })
        .await
        .map_err(|_| PeerDownloadError::EngineRejected)?
        .map_err(|_| PeerDownloadError::EngineRejected)
    }

    async fn try_apply_audio_layer_from_local_cache(
        &self,
        req_epoch: u64,
        peer_id: Option<&str>,
        descriptor_sha: &str,
        expected_audio_sha: &str,
        hero_slug: &str,
    ) -> Option<Result<PeerFetchOutcome, PeerDownloadError>> {
        let cached = self.engine.cached_blob_path(expected_audio_sha);
        if cached.exists() {
            match tokio::fs::read(&cached).await {
                Ok(bytes)
                    if bytes.len() <= MAX_DIRECT_SLICE_BYTES
                        && detect_payload_format(&bytes) == PayloadFormat::Vpk
                        && sha256_hex(&bytes) == expected_audio_sha =>
                {
                    self.engine.touch_cached_blob(&cached);
                    return Some(
                        match self
                            .apply_peer_audio_layer_blocking(
                                req_epoch,
                                peer_id.map(str::to_string),
                                descriptor_sha.to_string(),
                                hero_slug.to_string(),
                                expected_audio_sha.to_string(),
                                (expected_audio_sha.to_string(), bytes),
                            )
                            .await
                        {
                            Ok(true) => Ok(PeerFetchOutcome {
                                source: PeerFetchSource::LocalCache,
                                applied_sha256: expected_audio_sha.to_string(),
                                archive_entry: None,
                            }),
                            _ => Err(PeerDownloadError::EngineRejected),
                        },
                    );
                }
                Ok(_) => {
                    let _ = tokio::fs::remove_file(&cached).await;
                }
                Err(_) => {}

            }
        }

        if let Some(pointer_path) = self.derived_slice_pointer_path(expected_audio_sha, hero_slug)
            && pointer_path.exists()
        {
            if let Ok(raw_ptr) = tokio::fs::read_to_string(&pointer_path).await
                && let Some(derived_sha) = normalize_sha256(&raw_ptr)
            {
                let derived_blob = self.engine.cached_blob_path(&derived_sha);
                if let Ok(bytes) = tokio::fs::read(&derived_blob).await
                    && bytes.len() <= MAX_DIRECT_SLICE_BYTES
                    && detect_payload_format(&bytes) == PayloadFormat::Vpk
                    && sha256_hex(&bytes) == derived_sha
                {
                    self.engine.touch_cached_blob(&derived_blob);
                    return Some(
                        match self
                            .apply_peer_audio_layer_blocking(
                                req_epoch,
                                peer_id.map(str::to_string),
                                descriptor_sha.to_string(),
                                hero_slug.to_string(),
                                expected_audio_sha.to_string(),
                                (derived_sha.clone(), bytes),
                            )
                            .await
                        {
                            Ok(true) => Ok(PeerFetchOutcome {
                                source: PeerFetchSource::LocalDerivedCache,
                                applied_sha256: derived_sha,
                                archive_entry: None,
                            }),
                            _ => Err(PeerDownloadError::EngineRejected),
                        },
                    );
                }
            }
            let _ = tokio::fs::remove_file(&pointer_path).await;
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_and_apply_audio_layer_scoped(
        &self,
        base_url: &str,
        req_epoch: u64,
        peer_id: Option<&str>,
        hero_slug: &str,
        descriptor_sha: &str,
        audio_layer: &AudioLayerDescriptor,
    ) -> Result<PeerFetchOutcome, PeerDownloadError> {
        let Some(expected_audio_sha) = normalize_sha256(&audio_layer.slice_sha256) else {
            self.engine.mark_peer_audio_download_failed_for_epoch(
                req_epoch,
                peer_id,
                Some(descriptor_sha),
                hero_slug,
                &audio_layer.slice_sha256,
                "Blocked: Hash Mismatch",
            );
            return Err(PeerDownloadError::InvalidHash(
                audio_layer.slice_sha256.clone(),
            ));
        };

        let dedup_key = (
            req_epoch,
            hero_slug.to_string(),
            format!("audio:{descriptor_sha}:{expected_audio_sha}"),
            peer_id.map(str::to_string),
        );
        let _dl_guard = {
            let mut g = self
                .in_flight_downloads
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !g.insert(dedup_key.clone()) {
                return Err(PeerDownloadError::Unavailable(
                    "audio layer download already in flight".into(),
                ));
            }
            InFlightKeyGuard {
                set: Arc::clone(&self.in_flight_downloads),
                key: Some(dedup_key),
            }
        };

        let _sem_permit = self
            .download_sem
            .acquire()
            .await
            .map_err(|_| PeerDownloadError::Unavailable("download semaphore closed".into()))?;

        if self.engine.match_epoch() != req_epoch {
            return Err(PeerDownloadError::Unavailable("match epoch changed".into()));
        }

        if let Some(cached_outcome) = self
            .try_apply_audio_layer_from_local_cache(
                req_epoch,
                peer_id,
                descriptor_sha,
                &expected_audio_sha,
                hero_slug,
            )
            .await
        {
            return cached_outcome;
        }

        let base_clean = base_url.trim_end_matches('/');
        let r2_url = format!("{base_clean}/v1/slices/{expected_audio_sha}");
        let primary_url = match audio_layer
            .download_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(u) if u.starts_with("http://") || u.starts_with("https://") => u.to_string(),
            Some(rel) if rel.starts_with('/') => format!("{base_clean}{rel}"),
            Some(other) => other.to_string(),
            None if audio_layer.source == "gamebanana"
                && audio_layer.gb_file_id.is_some_and(|id| id > 0) =>
            {
                format!(
                    "https://gamebanana.com/dl/{}",
                    audio_layer.gb_file_id.unwrap()
                )
            }
            None => r2_url.clone(),
        };

        let validated_primary = match validate_download_url_with_mirrors(
            &primary_url,
            base_clean,
            &self.loopback_gb_mirrors,
        ) {
            Ok(url) => url,
            Err(reason) => {
                self.engine.mark_peer_audio_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(descriptor_sha),
                    hero_slug,
                    &audio_layer.slice_sha256,
                    "Blocked: Unsafe URL",
                );
                return Err(PeerDownloadError::UnsafeUrl(reason));
            }
        };

        let primary_is_gb = self.is_gamebanana_url(&validated_primary);
        if !primary_is_gb {
            if !self
                .engine
                .is_r2_allowed_for_descriptor(peer_id, false, true)
            {
                let status = if self.engine.settings().streamer_sfw_only {
                    "Blocked: Streamer SFW"
                } else {
                    "Blocked: Unverified Upload"
                };
                self.engine.mark_peer_audio_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(descriptor_sha),
                    hero_slug,
                    &audio_layer.slice_sha256,
                    status,
                );
                return Err(PeerDownloadError::Unavailable(status.into()));
            }
            return self
                .fetch_direct_r2_audio_layer(
                    &primary_url,
                    base_clean,
                    req_epoch,
                    peer_id,
                    hero_slug,
                    descriptor_sha,
                    &expected_audio_sha,
                    PeerFetchSource::DirectR2,
                )
                .await;
        }

        let primary_failure = match self
            .download_bounded(&primary_url, base_clean, MAX_GB_ARCHIVE_BYTES, None)
            .await
        {
            Ok((raw_bytes, _)) => {
                let catalog = Arc::clone(&self.engine.catalog);
                let hero = hero_slug.to_string();
                let exp = expected_audio_sha.clone();
                let extracted = tokio::task::spawn_blocking(move || {
                    extract_hero_slice_from_payload(
                        &raw_bytes,
                        &catalog,
                        &hero,
                        Some(&exp),
                        &ArchiveLimits::default(),
                    )
                })
                .await;
                match extracted {
                    Ok(Ok(resolved)) => {
                        if resolved.hash_match.is_some() {
                            let applied_sha = resolved.vpk_sha256.clone();
                            let source = match resolved.source_format {
                                PayloadFormat::Zip => PeerFetchSource::GameBananaZip,
                                _ => PeerFetchSource::GameBananaDirectVpk,
                            };
                            return match self
                                .apply_peer_audio_layer_blocking(
                                    req_epoch,
                                    peer_id.map(str::to_string),
                                    descriptor_sha.to_string(),
                                    hero_slug.to_string(),
                                    expected_audio_sha.to_string(),
                                    (applied_sha.clone(), resolved.vpk_bytes),
                                )
                                .await
                            {
                                Ok(true) => {
                                    if applied_sha != expected_audio_sha {
                                        self.store_derived_slice_pointer(
                                            &expected_audio_sha,
                                            hero_slug,
                                            &applied_sha,
                                        )
                                        .await;
                                    }
                                    Ok(PeerFetchOutcome {
                                        source,
                                        applied_sha256: applied_sha,
                                        archive_entry: resolved.selected_archive_entry,
                                    })
                                }
                                _ => Err(PeerDownloadError::EngineRejected),
                            };
                        }
                        PrimaryGbFailure::HashMismatch
                    }
                    Ok(Err(arch_err)) if arch_err.is_hard_security_rejection() => {
                        let msg = arch_err.to_string();
                        self.engine.mark_peer_audio_download_failed_for_epoch(
                            req_epoch,
                            peer_id,
                            Some(descriptor_sha),
                            hero_slug,
                            &audio_layer.slice_sha256,
                            "Blocked: Unsafe Archive",
                        );
                        return Err(PeerDownloadError::UnsafeArchive(msg));
                    }
                    Ok(Err(arch_err)) => match arch_err {
                        gb_archive::ArchiveError::OversizedPayload { .. }
                        | gb_archive::ArchiveError::SlicedVpkOversized { .. } => {
                            PrimaryGbFailure::Oversized
                        }
                        other => PrimaryGbFailure::Unavailable(other.to_string()),
                    },
                    Err(join_err) => {
                        PrimaryGbFailure::Unavailable(format!("archive worker failed: {join_err}"))
                    }
                }
            }
            Err(DownloadFailure::UnsafeUrl(reason)) => {
                self.engine.mark_peer_audio_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(descriptor_sha),
                    hero_slug,
                    &audio_layer.slice_sha256,
                    "Blocked: Unsafe URL",
                );
                return Err(PeerDownloadError::UnsafeUrl(reason));
            }
            Err(DownloadFailure::BlockedRedirect(reason)) => {
                self.engine.mark_peer_audio_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(descriptor_sha),
                    hero_slug,
                    &audio_layer.slice_sha256,
                    "Blocked: Unsafe URL",
                );
                return Err(PeerDownloadError::BlockedRedirect(reason));
            }
            Err(DownloadFailure::Oversized) => PrimaryGbFailure::Oversized,
            Err(DownloadFailure::HttpStatus(code)) => {
                PrimaryGbFailure::Unavailable(format!("GameBanana HTTP {code}"))
            }
            Err(DownloadFailure::Transport(msg)) => PrimaryGbFailure::Unavailable(msg),
        };

        if primary_url != r2_url
            && self
                .engine
                .is_r2_allowed_for_descriptor(peer_id, false, true)
        {
            match self
                .download_bounded(&r2_url, base_clean, MAX_DIRECT_SLICE_BYTES, Some(&expected_audio_sha))
                .await
            {
                Ok((r2_bytes, r2_sha)) => {
                    self.engine.downgrade_peer_audio_layer_to_r2(
                        req_epoch,
                        peer_id,
                        descriptor_sha,
                        hero_slug,
                        &expected_audio_sha,
                    );
                    return self
                        .verify_decode_and_apply_r2_audio_layer(
                            req_epoch,
                            peer_id,
                            hero_slug,
                            descriptor_sha,
                            &expected_audio_sha,
                            r2_bytes,
                            &r2_sha,
                            PeerFetchSource::R2FallbackAfterGameBanana,
                        )
                        .await;
                }
                Err(DownloadFailure::Oversized) => {
                    self.engine.mark_peer_audio_download_failed_for_epoch(
                        req_epoch,
                        peer_id,
                        Some(descriptor_sha),
                        hero_slug,
                        &audio_layer.slice_sha256,
                        "Blocked: Oversized",
                    );
                    return Err(PeerDownloadError::Oversized);
                }
                Err(DownloadFailure::UnsafeUrl(reason)) => {
                    self.engine.mark_peer_audio_download_failed_for_epoch(
                        req_epoch,
                        peer_id,
                        Some(descriptor_sha),
                        hero_slug,
                        &audio_layer.slice_sha256,
                        "Blocked: Unsafe URL",
                    );
                    return Err(PeerDownloadError::UnsafeUrl(reason));
                }
                Err(DownloadFailure::BlockedRedirect(reason)) => {
                    self.engine.mark_peer_audio_download_failed_for_epoch(
                        req_epoch,
                        peer_id,
                        Some(descriptor_sha),
                        hero_slug,
                        &audio_layer.slice_sha256,
                        "Blocked: Unsafe URL",
                    );
                    return Err(PeerDownloadError::BlockedRedirect(reason));
                }
                Err(_) => {
                    // Fall through to preserve the primary GameBanana failure reason
                    // (e.g. HashMismatch / Oversized) instead of masking it as Vanilla fallback.
                }
            }
        }

        match primary_failure {
            PrimaryGbFailure::HashMismatch => {
                self.engine.mark_peer_audio_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(descriptor_sha),
                    hero_slug,
                    &audio_layer.slice_sha256,
                    "Blocked: Hash Mismatch",
                );
                Err(PeerDownloadError::HashMismatch)
            }
            PrimaryGbFailure::Oversized => {
                self.engine.mark_peer_audio_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(descriptor_sha),
                    hero_slug,
                    &audio_layer.slice_sha256,
                    "Blocked: Oversized",
                );
                Err(PeerDownloadError::Oversized)
            }
            PrimaryGbFailure::Unavailable(reason) => {
                self.engine.mark_peer_audio_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(descriptor_sha),
                    hero_slug,
                    &audio_layer.slice_sha256,
                    "Vanilla fallback",
                );
                Err(PeerDownloadError::Unavailable(reason))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_direct_r2_audio_layer(
        &self,
        url: &str,
        base_clean: &str,
        req_epoch: u64,
        peer_id: Option<&str>,
        hero_slug: &str,
        descriptor_sha: &str,
        expected_audio_sha: &str,
        source: PeerFetchSource,
    ) -> Result<PeerFetchOutcome, PeerDownloadError> {
        let (wire_bytes, wire_sha_actual) = match self
            .download_bounded(url, base_clean, MAX_DIRECT_SLICE_BYTES, Some(expected_audio_sha))
            .await
        {
            Ok(pair) => pair,
            Err(DownloadFailure::Oversized) => {
                self.engine.mark_peer_audio_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(descriptor_sha),
                    hero_slug,
                    expected_audio_sha,
                    "Blocked: Oversized",
                );
                return Err(PeerDownloadError::Oversized);
            }
            Err(DownloadFailure::UnsafeUrl(reason)) => {
                self.engine.mark_peer_audio_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(descriptor_sha),
                    hero_slug,
                    expected_audio_sha,
                    "Blocked: Unsafe URL",
                );
                return Err(PeerDownloadError::UnsafeUrl(reason));
            }
            Err(DownloadFailure::BlockedRedirect(reason)) => {
                self.engine.mark_peer_audio_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(descriptor_sha),
                    hero_slug,
                    expected_audio_sha,
                    "Blocked: Unsafe URL",
                );
                return Err(PeerDownloadError::BlockedRedirect(reason));
            }
            Err(DownloadFailure::HttpStatus(code)) => {
                self.engine.mark_peer_audio_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(descriptor_sha),
                    hero_slug,
                    expected_audio_sha,
                    "Vanilla fallback",
                );
                return Err(PeerDownloadError::Unavailable(format!("HTTP {code}")));
            }
            Err(DownloadFailure::Transport(msg)) => {
                self.engine.mark_peer_audio_download_failed_for_epoch(
                    req_epoch,
                    peer_id,
                    Some(descriptor_sha),
                    hero_slug,
                    expected_audio_sha,
                    "Vanilla fallback",
                );
                return Err(PeerDownloadError::Unavailable(msg));
            }
        };

        self.verify_decode_and_apply_r2_audio_layer(
            req_epoch,
            peer_id,
            hero_slug,
            descriptor_sha,
            expected_audio_sha,
            wire_bytes,
            &wire_sha_actual,
            source,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn verify_decode_and_apply_r2_audio_layer(
        &self,
        req_epoch: u64,
        peer_id: Option<&str>,
        hero_slug: &str,
        descriptor_sha: &str,
        expected_audio_sha: &str,
        wire_bytes: Vec<u8>,
        wire_sha_actual: &str,
        source: PeerFetchSource,
    ) -> Result<PeerFetchOutcome, PeerDownloadError> {
        let format = detect_payload_format(&wire_bytes);
        if !matches!(format, PayloadFormat::Vpk | PayloadFormat::SyncBundle) {
            self.engine.mark_peer_audio_download_failed_for_epoch(
                req_epoch,
                peer_id,
                Some(descriptor_sha),
                hero_slug,
                expected_audio_sha,
                "Blocked: Corrupt VPK",
            );
            return Err(PeerDownloadError::CorruptVpk(
                "audio layer payload is neither a VPK v2 archive nor a SYNC v1 bundle".into(),
            ));
        }

        if wire_sha_actual != expected_audio_sha {
            self.engine.mark_peer_audio_download_failed_for_epoch(
                req_epoch,
                peer_id,
                Some(descriptor_sha),
                hero_slug,
                expected_audio_sha,
                "Blocked: Hash Mismatch",
            );
            return Err(PeerDownloadError::HashMismatch);
        }

        let (vpk_bytes, applied_sha) = match format {
            PayloadFormat::Vpk => (wire_bytes, expected_audio_sha.to_string()),
            PayloadFormat::SyncBundle => {
                let decoded = tokio::task::spawn_blocking(move || {
                    decode_sync_bundle(&wire_bytes, MAX_DIRECT_SLICE_BYTES)
                })
                .await
                .map_err(|e| {
                    self.engine.mark_peer_audio_download_failed_for_epoch(
                        req_epoch,
                        peer_id,
                        Some(descriptor_sha),
                        hero_slug,
                        expected_audio_sha,
                        "Blocked: Corrupt VPK",
                    );
                    PeerDownloadError::CorruptVpk(format!("SYNC decode worker failed: {e}"))
                })?
                .map_err(|e| {
                    self.engine.mark_peer_audio_download_failed_for_epoch(
                        req_epoch,
                        peer_id,
                        Some(descriptor_sha),
                        hero_slug,
                        expected_audio_sha,
                        "Blocked: Corrupt VPK",
                    );
                    PeerDownloadError::CorruptVpk(e.to_string())
                })?;

                if detect_payload_format(&decoded) != PayloadFormat::Vpk {
                    self.engine.mark_peer_audio_download_failed_for_epoch(
                        req_epoch,
                        peer_id,
                        Some(descriptor_sha),
                        hero_slug,
                        expected_audio_sha,
                        "Blocked: Corrupt VPK",
                    );
                    return Err(PeerDownloadError::CorruptVpk(
                        "decoded SYNC audio layer payload is not a valid VPK v2 archive".into(),
                    ));
                }
                let decoded_sha = sha256_hex(&decoded);
                (decoded, decoded_sha)
            }
            _ => unreachable!(),
        };

        match self
            .apply_peer_audio_layer_blocking(
                req_epoch,
                peer_id.map(str::to_string),
                descriptor_sha.to_string(),
                hero_slug.to_string(),
                expected_audio_sha.to_string(),
                (applied_sha.clone(), vpk_bytes),
            )
            .await
        {
            Ok(true) => {
                if applied_sha != expected_audio_sha {
                    self.store_derived_slice_pointer(expected_audio_sha, hero_slug, &applied_sha)
                        .await;
                }
                Ok(PeerFetchOutcome {
                    source,
                    applied_sha256: applied_sha,
                    archive_entry: None,
                })
            }
            _ => Err(PeerDownloadError::EngineRejected),
        }
    }
}

#[cfg(test)]
mod upload_tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::AtomicBool;

    use axum::Router;
    use axum::routing::{delete, post, put};
    use glamour_vrf::kv3_ast::{Kv3Document, Kv3Node, Kv3Value};
    use glamour_vrf::sound_switch::EIGHT_TRACK_SOUNDSTACK_PATH;
    use glamour_vrf::vpk::{VPK_INLINE_ARCHIVE, VpkArchive, VpkDirSpec, build_vpk_v2_dir, crc32};
    use glamour_vrf::vrf::{RESOURCE_HEADER_VERSION, VrfBlock, VrfResource};

    use crate::config::GlamourSettings;
    use crate::identity::DeviceIdentity;

    #[test]
    fn audio_only_success_overrides_skin_failure() {
        use HeroSyncOutcome::*;
        assert_eq!(SkippedTooBig.with_audio_fallback(Published), Published);
        assert_eq!(Blocked.with_audio_fallback(Cancelled), Cancelled);
        assert_eq!(SkippedTooBig.with_audio_fallback(Failed), SkippedTooBig);
    }

    #[test]
    fn cache_miss_only_evicts_proven_corruption() {
        let path = std::env::temp_dir().join(crate::identity::random_session_token());
        let sha = sha256_hex(b"valid");
        std::fs::write(&path, b"valid").unwrap();
        evict_if_corrupt(&path, &sha);
        assert!(path.exists());
        std::fs::write(&path, b"bad").unwrap();
        evict_if_corrupt(&path, &sha);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn retries_partial_and_wrong_digest_with_fresh_body() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let counter = attempts.clone();
        let app = Router::new().route("/v1/slices/{sha}", axum::routing::get(move || {
            let attempt = counter.fetch_add(1, Ordering::SeqCst);
            async move {
                match attempt {
                    0 => (axum::http::StatusCode::PARTIAL_CONTENT, "complete"),
                    1 => (axum::http::StatusCode::OK, "wrong"),
                    _ => (axum::http::StatusCode::OK, "complete"),
                }
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (engine, dir) = minimal_test_engine(&url);
        let sha = sha256_hex(b"complete");
        let result = SyncClient::new(engine)
            .download_bounded(&format!("{url}/v1/slices/{sha}"), &url, 100, Some(&sha))
            .await.unwrap();
        assert_eq!(result, (b"complete".to_vec(), sha));
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        server.abort();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn warm_room_blobs_only_attempts_cached_unconfirmed_remote_mods() {
        let (engine, dir) = minimal_test_engine("http://127.0.0.1");
        let client = SyncClient::new(engine.clone());
        let epoch = engine.match_epoch();
        let bytes = build_vpk_v2_dir(&[], &[]).unwrap();
        let sha = sha256_hex(&bytes);
        let desc = HeroModDescriptor {
            hero_slug: "drifter".into(), slice_sha256: sha.clone(),
            source: "r2".into(), download_url: None, display_name: "test".into(),
            byte_size: bytes.len() as u64, has_visuals: true, has_audio: false,
            verified_sfw: true, nsfw: false, gb_mod_id: None, gb_file_id: None,
            audio_layer: None, report_count: None,
        };
        let mut peers = [PeerStateWire {
            device_id: DeviceIdentity::generate().device_id, confirmed_hero: None,
            roster_heroes: vec!["drifter".into()], mods: BTreeMap::from([("drifter".into(), desc)]),
        }];
        assert_eq!(client.warm_room_blobs(epoch, &peers).unwrap().await.unwrap(), 0);
        let path = engine.cached_blob_path(&sha);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
        assert_eq!(client.warm_room_blobs(epoch + 1, &peers).unwrap().await.unwrap(), 0);
        assert_eq!(client.warm_room_blobs(epoch, &peers).unwrap().await.unwrap(), 1);
        assert!(client.prefetch_inflight.lock().unwrap().is_empty());
        assert!(engine.bank.active_hero_state("drifter").is_none());
        peers[0].confirmed_hero = Some("drifter".into());
        assert!(client.warm_room_blobs(epoch, &peers).is_none());
        peers[0].confirmed_hero = None;
        peers[0].device_id = engine.identity.device_id.clone();
        assert!(client.warm_room_blobs(epoch, &peers).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn upload_retries_after_rate_limit() {
        use axum::http::StatusCode;
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let times = attempts.clone();
        let app = Router::new().route("/v1/slices/{sha}", put(move |body: Bytes| {
            assert_eq!(&body[..], b"slice");
            let mut times = times.lock().unwrap();
            times.push(Instant::now());
            let first = times.len() == 1;
            async move {
                if first {
                    (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "1")], "")
                } else {
                    (StatusCode::OK, [("content-type", "application/json")], "{}")
                }
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (engine, dir) = minimal_test_engine(&url);
        let result = SyncClient::new(engine).upload_slice_with_meta(
            &url, &sha256_hex(b"slice"), b"slice", "drifter", "test", true, false,
        ).await;
        assert!(result.is_some());
        let times = attempts.lock().unwrap();
        assert_eq!(times.len(), 2);
        assert!(times[1] - times[0] >= Duration::from_secs(1));
        server.abort();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn retry_after_covers_the_worker_rate_limit_window() {
        let mut headers = reqwest::header::HeaderMap::new();
        for (value, seconds) in [("0", 1), ("38", 38), ("60", 60), ("3600", 60)] {
            headers.insert(reqwest::header::RETRY_AFTER, value.parse().unwrap());
            assert_eq!(retry_backoff_duration(0, Some(&headers)), Duration::from_secs(seconds));
        }
        headers.insert(reqwest::header::RETRY_AFTER, "invalid".parse().unwrap());
        assert_eq!(retry_backoff_duration(1, Some(&headers)), Duration::from_millis(750));
    }

    fn minimal_test_engine(srv_url: &str) -> (Arc<GlamourEngine>, PathBuf) {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir().join(format!(
            "glamour_upload_unit_{}_{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let addons = base.join("addons");
        let library = base.join("library");
        let cache = base.join("cache");
        std::fs::create_dir_all(&addons).unwrap();
        std::fs::create_dir_all(&library).unwrap();
        std::fs::create_dir_all(&cache).unwrap();

        let serialize_kv3 = |root: Kv3Node| {
            Kv3Document {
                format_guid: [0u8; 16],
                comp_method: 0,
                root,
            }
            .serialize(false)
            .unwrap()
        };
        let soundstack = VrfResource {
            header_version: RESOURCE_HEADER_VERSION,
            resource_version: 1,
            blocks: vec![VrfBlock {
                tag: *b"DATA",
                data: serialize_kv3(Kv3Node::object(vec![(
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
                )])),
            }],
            trailing_data: Vec::new(),
        }
        .serialize()
        .unwrap();
        let heroes_vdata = VrfResource {
            header_version: RESOURCE_HEADER_VERSION,
            resource_version: 1,
            blocks: vec![VrfBlock {
                tag: *b"DATA",
                data: serialize_kv3(Kv3Node::object(vec![(
                    "hero_drifter".into(),
                    Kv3Node::object(vec![
                        (
                            "m_HeroID".into(),
                            Kv3Node {
                                flag: 0,
                                value: Kv3Value::Int32(1),
                            },
                        ),
                        ("m_bDisabled".into(), Kv3Node::bool(false)),
                        (
                            "m_eHeroDevelopmentState".into(),
                            Kv3Node::string("k_eHeroDevelopmentState_Released"),
                        ),
                        (
                            "m_strModelName".into(),
                            Kv3Node::string("models/heroes_staging/drifter/drifter.vmdl"),
                        ),
                    ]),
                )])),
            }],
            trailing_data: Vec::new(),
        }
        .serialize()
        .unwrap();

        let entries: [(&str, &[u8]); 2] = [
            (EIGHT_TRACK_SOUNDSTACK_PATH, &soundstack),
            ("scripts/heroes.vdata_c", &heroes_vdata),
        ];
        let mut specs = Vec::new();
        let mut inline = Vec::new();
        for (p, b) in entries {
            specs.push(VpkDirSpec {
                path: p.into(),
                crc32: crc32(b),
                archive_index: VPK_INLINE_ARCHIVE,
                entry_offset: inline.len() as u32,
                entry_length: b.len() as u32,
            });
            inline.extend_from_slice(b);
        }
        let stock_path = base.join("pak01_dir.vpk");
        std::fs::write(&stock_path, build_vpk_v2_dir(&specs, &inline).unwrap()).unwrap();
        let stock = Arc::new(VpkArchive::open(stock_path).unwrap());

        let cfg_path = base.join("settings.json");
        GlamourSettings {
            server_url: srv_url.to_string(),
            ..Default::default()
        }
        .save(&cfg_path)
        .unwrap();
        let engine = GlamourEngine::initialize(
            DeviceIdentity::generate(),
            stock,
            &addons,
            &library,
            cfg_path,
            cache,
            BTreeMap::new(),
            false,
        )
        .unwrap();
        (engine, base)
    }

    #[test]
    fn join_flush_throttles_bulk_batches_and_prioritizes_confirmed_hero() {
        // 1. Confirmed local hero change flushes immediately once the 400ms safety floor passes,
        //    even while a bulk batch sync is active (batch_sync_depth > 0).
        assert!(!should_flush_join_update(
            Duration::from_millis(399),
            1,
            true
        ));
        assert!(should_flush_join_update(
            Duration::from_millis(400),
            1,
            true
        ));
        assert!(should_flush_join_update(
            Duration::from_millis(400),
            0,
            true
        ));

        // 2. Active batch sync without a confirmed-hero change throttles to WS_JOIN_BATCH_INTERVAL (3000ms).
        assert!(!should_flush_join_update(
            Duration::from_millis(400),
            1,
            false
        ));
        assert!(!should_flush_join_update(
            WS_JOIN_DEBOUNCE_IDLE,
            1,
            false
        ));
        assert!(!should_flush_join_update(
            Duration::from_millis(2999),
            2,
            false
        ));
        assert!(should_flush_join_update(
            WS_JOIN_BATCH_INTERVAL,
            1,
            false
        ));

        // 3. Idle tweaks coalesce to WS_JOIN_DEBOUNCE_IDLE (900ms).
        assert!(!should_flush_join_update(
            Duration::from_millis(400),
            0,
            false
        ));
        assert!(!should_flush_join_update(
            Duration::from_millis(899),
            0,
            false
        ));
        assert!(should_flush_join_update(
            WS_JOIN_DEBOUNCE_IDLE,
            0,
            false
        ));

        // 4. Final flush occurs immediately once the batch ends if elapsed >= 900ms
        //    (without waiting for the remaining 3000ms batch window).
        let mid_batch_elapsed = Duration::from_millis(1200);
        assert!(!should_flush_join_update(mid_batch_elapsed, 1, false));
        assert!(should_flush_join_update(mid_batch_elapsed, 0, false));

        // Verify confirmed_hero_sha extraction helper.
        let sig = vec![
            ("abrams".to_string(), "sha_a".to_string()),
            ("calico".to_string(), "sha_c".to_string()),
        ];
        assert_eq!(confirmed_hero_sha(None, &sig), None);
        assert_eq!(confirmed_hero_sha(Some("bebop"), &sig), None);
        assert_eq!(
            confirmed_hero_sha(Some("abrams"), &sig),
            Some("sha_a".to_string())
        );
    }

    #[test]
    fn upload_timeouts_scale_for_realistic_home_uplinks() {
        assert_eq!(upload_request_timeout(1024 * 1024), Duration::from_secs(90));
        let part_8mib = upload_request_timeout(MULTIPART_PART_BYTES);
        assert!(
            part_8mib >= Duration::from_secs(120) && part_8mib < Duration::from_secs(300),
            "8 MiB multipart part timeout must accommodate slow uplinks while staying within 300s auth replay window: {part_8mib:?}"
        );
        assert_eq!(
            upload_request_timeout(SINGLE_PUT_MAX_BYTES),
            Duration::from_secs(300)
        );
        let comp_160mib = multipart_complete_timeout(160 * 1024 * 1024);
        assert!(comp_160mib >= Duration::from_secs(160) && comp_160mib <= Duration::from_secs(180));
    }

    #[tokio::test]
    async fn multipart_upload_cancels_mid_part_and_aborts_r2_session() {
        let part_started = Arc::new(tokio::sync::Notify::new());
        let aborted = Arc::new(AtomicBool::new(false));
        let abort_notify = Arc::new(tokio::sync::Notify::new());

        let ps = Arc::clone(&part_started);
        let ab = Arc::clone(&aborted);
        let an = Arc::clone(&abort_notify);
        let app = Router::new()
            .route(
                "/v1/slices/{sha}/multipart/init",
                post(|| async {
                    axum::Json(serde_json::json!({
                        "deduplicated": false,
                        "uploadId": "a1b2c3d4e5f60718293a4b5c6d7e8f90"
                    }))
                }),
            )
            .route(
                "/v1/slices/{sha}/multipart/{upload_id}/part/{part_num}",
                put(move || {
                    let ps = Arc::clone(&ps);
                    async move {
                        ps.notify_one();
                        // Simulate a slow in-flight part upload that would otherwise block for 10s.
                        tokio::time::sleep(Duration::from_secs(10)).await;
                        axum::Json(serde_json::json!({ "partNumber": 1, "etag": "e1" }))
                    }
                }),
            )
            .route(
                "/v1/slices/{sha}/multipart/{upload_id}",
                delete(move || {
                    let ab = Arc::clone(&ab);
                    let an = Arc::clone(&an);
                    async move {
                        ab.store(true, Ordering::SeqCst);
                        an.notify_one();
                        axum::Json(serde_json::json!({ "aborted": true }))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv_url = format!("http://{addr}");
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let (engine, base) = minimal_test_engine(&srv_url);
        let client = SyncClient::new(engine);
        let payload = vec![0x42u8; 64];
        let sha = sha256_hex(&payload);
        let (cancel_tx, mut cancel_rx) = watch::channel(false);

        let c2 = client.clone();
        let url2 = srv_url.clone();
        let sha2 = sha.clone();
        let upload_task = tokio::spawn(async move {
            c2.upload_slice_multipart_inner(
                &url2,
                &sha2,
                &payload,
                32,
                "drifter",
                "Drifter Skin",
                true,
                false,
                None,
                Some(&mut cancel_rx),
            )
            .await
        });

        tokio::time::timeout(Duration::from_secs(2), part_started.notified())
            .await
            .expect("part 1 upload should reach mock server");
        let t0 = Instant::now();
        let _ = cancel_tx.send(true);

        let outcome = tokio::time::timeout(Duration::from_secs(2), upload_task)
            .await
            .expect("cancelled multipart upload must return promptly instead of waiting 10s")
            .unwrap();
        assert!(
            matches!(outcome, UploadAttemptOutcome::Cancelled),
            "expected Cancelled outcome"
        );
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "cancellation should abort mid-part immediately"
        );

        tokio::time::timeout(Duration::from_secs(2), abort_notify.notified())
            .await
            .expect("cancelled multipart upload must fire DELETE abort to clean up R2 staging");
        assert!(aborted.load(Ordering::SeqCst));

        srv.abort();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn happy_eyeballs_interleaves_ipv6_and_ipv4_preserving_first_family() {
        let v6_a: SocketAddr = "[2001:db8::1]:443".parse().unwrap();
        let v6_b: SocketAddr = "[2001:db8::2]:443".parse().unwrap();
        let v4_a: SocketAddr = "198.51.100.1:443".parse().unwrap();
        let v4_b: SocketAddr = "198.51.100.2:443".parse().unwrap();

        let interleaved_v6_first = interleave_addrs_rfc8305(vec![v6_a, v6_a, v6_b, v4_a, v4_a, v4_b]);
        assert_eq!(interleaved_v6_first, vec![v6_a, v4_a, v6_b, v4_b]);

        let interleaved_v4_first = interleave_addrs_rfc8305(vec![v4_a, v4_b, v6_a, v4_b]);
        assert_eq!(interleaved_v4_first, vec![v4_a, v6_a, v4_b]);
    }

    #[tokio::test]
    async fn happy_eyeballs_connect_falls_back_fast_when_first_addr_fails() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let good_addr = listener.local_addr().unwrap();
        let accept_task = tokio::spawn(async move {
            let _ = listener.accept().await;
        });

        // Reserve and close a port so connecting to it refuses immediately.
        let dead_addr = {
            let l = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            l.local_addr().unwrap()
        };

        let t0 = Instant::now();
        let stream = connect_tcp_happy_eyeballs(
            vec![dead_addr, good_addr],
            Duration::from_millis(250),
        )
        .await
        .expect("Happy Eyeballs must connect via healthy fallback address");
        assert_eq!(stream.peer_addr().unwrap(), good_addr);
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "fast-fail fallback must not stall on dead address"
        );
        let _ = accept_task.await;
    }

    #[tokio::test]
    async fn happy_eyeballs_races_second_addr_after_stagger_when_first_addr_stalls() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let good_addr = listener.local_addr().unwrap();
        let accept_task = tokio::spawn(async move {
            let _ = listener.accept().await;
        });

        // TEST-NET-1 / non-routable documentation IPv6 blackhole (or fast ENETUNREACH on v4-only hosts):
        // either way, Happy Eyeballs MUST complete within < 1s via the healthy IPv4 loopback addr!
        let blackhole_v6: SocketAddr = "[2001:db8::1]:443".parse().unwrap();
        let t0 = Instant::now();
        let stream = connect_tcp_happy_eyeballs(
            vec![blackhole_v6, good_addr],
            Duration::from_millis(80),
        )
        .await
        .expect("Happy Eyeballs must race past stalled/unreachable IPv6 to healthy IPv4");
        assert_eq!(stream.peer_addr().unwrap(), good_addr);
        assert!(
            t0.elapsed() < Duration::from_secs(1),
            "Happy Eyeballs took {:?} instead of racing IPv4 after 80ms stagger",
            t0.elapsed()
        );
        let _ = accept_task.await;
    }
}
