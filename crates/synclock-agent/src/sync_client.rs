//! Outbound HTTP & WebSocket client talking to `server/` (Cloudflare Workers + Durable Objects + R2)
//! and GameBanana CDN.

#[path = "gb_archive.rs"]
pub mod gb_archive;

use std::error::Error as StdError;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use reqwest::Url;
use serde::Deserialize;
use thiserror::Error;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use crate::config::{HeroModDescriptor, PeerStateWire};
use crate::engine::SynclockEngine;
use crate::identity::sha256_hex;
use gb_archive::{
    ArchiveLimits, MAX_DIRECT_SLICE_BYTES, MAX_GB_ARCHIVE_BYTES, PayloadFormat,
    detect_payload_format, extract_hero_slice_from_payload,
};

const MAX_DOWNLOAD_REDIRECTS: usize = 3;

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

/// Validates that an untrusted peer mod download URL (or any redirect target) strictly
/// points either to:
/// 1. The user's configured Synclock server `/v1/slices/<64-hex>` endpoint, OR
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModIndexEntry {
    source: String,
    gb_mod_id: Option<u64>,
    gb_file_id: Option<u64>,
    download_url: Option<String>,
    nsfw: bool,
    verified_sfw: bool,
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

#[derive(Clone)]
pub struct SyncClient {
    http: reqwest::Client,
    engine: Arc<SynclockEngine>,
    loopback_gb_mirrors: Arc<Vec<Url>>,
}

impl SyncClient {
    pub fn new(engine: Arc<SynclockEngine>) -> Self {
        Self::build(engine, Vec::new())
    }

    /// Constructs a `SyncClient` allowing additional strictly loopback (`127.0.0.1`/`localhost`/`[::1]`)
    /// origins to act as mock GameBanana download/CDN servers during offline integration tests.
    pub fn with_loopback_gb_mirrors(
        engine: Arc<SynclockEngine>,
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

    fn build(engine: Arc<SynclockEngine>, mirrors: Vec<Url>) -> Self {
        let mirrors_arc = Arc::new(mirrors);
        let engine_for_policy = Arc::clone(&engine);
        let mirrors_for_policy = Arc::clone(&mirrors_arc);
        let redirect_policy = reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= MAX_DOWNLOAD_REDIRECTS {
                return attempt.error("blocked redirect: too many redirects");
            }
            let server_url = engine_for_policy.settings().server_url;
            match validate_download_url_with_mirrors(
                attempt.url().as_str(),
                &server_url,
                &mirrors_for_policy,
            ) {
                Ok(_) => attempt.follow(),
                Err(reason) => attempt.error(format!("blocked redirect: {reason}")),
            }
        });
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .redirect(redirect_policy)
            .user_agent("Synclock/0.1")
            .build()
            .expect("reqwest client");
        Self {
            http,
            engine,
            loopback_gb_mirrors: mirrors_arc,
        }
    }

    fn is_gamebanana_url(&self, url: &Url) -> bool {
        if matches_loopback_gb_mirror(url, &self.loopback_gb_mirrors) {
            return true;
        }
        matches!(
            url.host_str().map(str::to_ascii_lowercase).as_deref(),
            Some("files.gamebanana.com" | "gamebanana.com")
        )
    }

    /// Background startup/rescan pass: resolves each local safe hero slice against `/v1/resolve-hash`
    /// and uploads deduplicated personal hero VPK slices (`<= 40 MiB`) to R2 when not already indexed.
    pub async fn sync_local_loadout_to_registry(&self) {
        let settings = self.engine.settings();
        if !settings.enabled {
            return;
        }
        let base_url = settings.server_url.trim_end_matches('/').to_string();
        let lib = self.engine.local_library_snapshot();
        let active_loadouts = self.engine.active_shareable_loadouts();

        for (slug, loadout) in &active_loadouts {
            self.sync_single_hero_loadout(&base_url, &lib, slug, loadout)
                .await;
        }
    }

    /// Background single-hero sync triggered immediately after switching a local skin or SFX mod:
    /// deduplicates against `/v1/resolve-hash` and uploads newly selected or combined Skin+SFX slices to R2.
    pub async fn sync_hero_loadout(&self, hero_slug: &str) {
        let settings = self.engine.settings();
        if !settings.enabled {
            return;
        }
        let base_url = settings.server_url.trim_end_matches('/').to_string();
        let lib = self.engine.local_library_snapshot();
        let active_loadouts = self.engine.active_shareable_loadouts();
        let Some(loadout) = active_loadouts.get(hero_slug) else {
            return;
        };
        self.sync_single_hero_loadout(&base_url, &lib, hero_slug, loadout)
            .await;
    }

    async fn sync_single_hero_loadout(
        &self,
        base_url: &str,
        lib: &crate::library::LocalModLibrary,
        slug: &str,
        loadout: &crate::engine::ActiveLocalHeroLoadout,
    ) {
        let Some(slice_key) = loadout.slice_key() else {
            return;
        };
        let display_name = loadout.display_name();
        let has_visuals = loadout.skin.is_some();
        let has_audio = loadout.audio.is_some();
        let single_mod = match (&loadout.skin, &loadout.audio) {
            (Some(s), None) => Some(s),
            (None, Some(a)) => Some(a),
            (Some(s), Some(a)) if s.id == a.id => Some(s),
            _ => None,
        };

        // 1. Check raw VPK hash first for single-mod loadouts (catches unmodified GameBanana mods cleanly).
        if let Some(m) = single_mod
            && let Some(entry) = self.resolve_hash(base_url, &m.raw_vpk_sha256).await
        {
            self.engine.register_published_descriptor(
                slice_key,
                HeroModDescriptor {
                    hero_slug: slug.to_string(),
                    slice_sha256: m.raw_vpk_sha256.clone(),
                    source: entry.source,
                    gb_mod_id: entry.gb_mod_id,
                    gb_file_id: entry.gb_file_id,
                    download_url: entry.download_url,
                    display_name,
                    byte_size: m.slice_byte_size,
                    has_visuals,
                    has_audio,
                    nsfw: entry.nsfw,
                    verified_sfw: entry.verified_sfw,
                },
            );
            return;
        }

        // 2. Export standalone single-hero slice VPK (merging Skin + SFX if separate) and upload to R2.
        let lib_clone = lib.clone();
        let skin_clone = loadout.skin.clone();
        let audio_clone = loadout.audio.clone();
        let Ok(Ok((vpk_bytes, vpk_sha))) = tokio::task::spawn_blocking(move || {
            lib_clone.export_combined_hero_slice_vpk(skin_clone.as_ref(), audio_clone.as_ref())
        })
        .await
        else {
            return;
        };
        if vpk_bytes.len() > 40 * 1024 * 1024 {
            eprintln!(
                "[synclock-sync] skipping upload for {slug}: slice ({} bytes) exceeds 40 MiB cap",
                vpk_bytes.len()
            );
            return;
        }
        if let Some(entry) = self.resolve_hash(base_url, &vpk_sha).await {
            self.engine.register_published_descriptor(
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
                },
            );
            return;
        }

        if self
            .upload_slice(
                base_url,
                &vpk_sha,
                vpk_bytes.clone(),
                slug,
                &display_name,
                has_visuals,
                has_audio,
            )
            .await
        {
            self.engine.register_published_descriptor(
                slice_key,
                HeroModDescriptor {
                    hero_slug: slug.to_string(),
                    slice_sha256: vpk_sha.clone(),
                    source: "r2".into(),
                    gb_mod_id: None,
                    gb_file_id: None,
                    download_url: Some(format!("{base_url}/v1/slices/{vpk_sha}")),
                    display_name,
                    byte_size: vpk_bytes.len() as u64,
                    has_visuals,
                    has_audio,
                    nsfw: false,
                    verified_sfw: false,
                },
            );
        }
    }

    async fn resolve_hash(&self, base_url: &str, sha256: &str) -> Option<ModIndexEntry> {
        let resp = self
            .http
            .post(format!("{base_url}/v1/resolve-hash"))
            .json(&serde_json::json!({ "sha256": sha256 }))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let body: ResolveHashResp = resp.json().await.ok()?;
        if body.found { body.entry } else { None }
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
    ) -> bool {
        let (ts, sig) = self.engine.identity.sign_request("put_slice", sha256);
        let resp = self
            .http
            .put(format!("{base_url}/v1/slices/{sha256}"))
            .header("X-Synclock-PubKey", &self.engine.identity.pub_key_hex)
            .header("X-Synclock-Ts", ts.to_string())
            .header("X-Synclock-Sig", sig)
            .header("X-Synclock-Hero", hero_slug)
            .header("X-Synclock-Name", display_name)
            .header("X-Synclock-Has-Visuals", if has_visuals { "true" } else { "false" })
            .header("X-Synclock-Has-Audio", if has_audio { "true" } else { "false" })
            .body(bytes)
            .send()
            .await;
        matches!(resp, Ok(r) if r.status().is_success())
    }

    pub async fn flag_mod(&self, slice_sha256: &str, reason: &str) -> bool {
        let base_url = self
            .engine
            .settings()
            .server_url
            .trim_end_matches('/')
            .to_string();
        let body = serde_json::json!({ "sha256": slice_sha256, "reason": reason }).to_string();
        let payload_sha = sha256_hex(body.as_bytes());
        let (ts, sig) = self.engine.identity.sign_request("flag", &payload_sha);
        let resp = self
            .http
            .post(format!("{base_url}/v1/flag"))
            .header("Content-Type", "application/json")
            .header("X-Synclock-PubKey", &self.engine.identity.pub_key_hex)
            .header("X-Synclock-Ts", ts.to_string())
            .header("X-Synclock-Sig", sig)
            .body(body)
            .send()
            .await;
        matches!(resp, Ok(r) if r.status().is_success())
    }

    /// Joins `GET /v1/match/:matchId/ws`, broadcasts local shareable mods, listens for peer
    /// `room_state` updates, and downloads/verifies/activates peer mods in parallel.
    pub async fn run_match_session(
        &self,
        match_id: String,
        wait_budget: Duration,
        mut cancel_rx: mpsc::Receiver<()>,
    ) {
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

        // Subscribe to local hero confirmations BEFORE connecting / sending `join`
        // so we never miss a roster report arriving while the handshake is in flight.
        let mut hero_confirmed_rx = self.engine.subscribe_hero_confirmed();

        let Ok((ws_stream, _)) = tokio_tungstenite::connect_async(&ws_url).await else {
            return;
        };
        let (mut write, mut read) = ws_stream.split();

        let (roster_heroes, mods) = self.engine.shareable_local_mods();
        let join_payload_sha = sha256_hex(match_id.as_bytes());
        let (ts, sig) = self.engine.identity.sign_request("join", &join_payload_sha);
        let join_msg = serde_json::json!({
            "type": "join",
            "deviceId": self.engine.identity.device_id,
            "pubKeyHex": self.engine.identity.pub_key_hex,
            "ts": ts,
            "sig": sig,
            "rosterHeroes": roster_heroes,
            "mods": mods,
        });
        if write.send(Message::Text(join_msg.to_string().into())).await.is_err() {
            return;
        }

        let mut last_sent_hero: Option<String> = None;
        let mut resend_hero_after_join = false;
        if let Some(slug) = self.engine.local_hero_slug() {
            let confirm_msg = serde_json::json!({
                "type": "hero_confirmed",
                "heroSlug": slug,
            });
            if write
                .send(Message::Text(confirm_msg.to_string().into()))
                .await
                .is_err()
            {
                return;
            }
            last_sent_hero = Some(slug);
        }

        let mut ping_tick = tokio::time::interval(Duration::from_secs(20));

        loop {
            tokio::select! {
                _ = cancel_rx.recv() => {
                    let _ = write.send(Message::Text(r#"{"type":"leave"}"#.into())).await;
                    let _ = write.close().await;
                    break;
                }
                _ = ping_tick.tick() => {
                    if write.send(Message::Text(r#"{"type":"ping"}"#.into())).await.is_err() {
                        break;
                    }
                }
                confirmed = hero_confirmed_rx.recv() => {
                    let maybe_slug = match confirmed {
                        Ok(slug) => Some(slug),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            self.engine.local_hero_slug()
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    };
                    if let Some(slug) = maybe_slug
                        && last_sent_hero.as_deref() != Some(slug.as_str())
                    {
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
                }
                msg = read.next() => {
                    let Some(Ok(frame)) = msg else { break; };
                    if let Message::Text(txt) = frame
                        && let Ok(parsed) = serde_json::from_str::<ServerRoomMsg>(&txt)
                    {
                        match parsed {
                            ServerRoomMsg::RoomState { peers, .. } => {
                                if resend_hero_after_join {
                                    resend_hero_after_join = false;
                                    if let Some(slug) = self.engine.local_hero_slug()
                                        && last_sent_hero.as_deref() != Some(slug.as_str())
                                    {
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
                                }
                                let deadline = Instant::now() + wait_budget;
                                let needed = self.engine.process_room_state(&peers, deadline);
                                for (slug, _peer_id, desc) in needed {
                                    let client = self.clone();
                                    let base = base_url.clone();
                                    tokio::spawn(async move {
                                        client.fetch_and_apply_peer_mod(&base, &slug, &desc).await;
                                    });
                                }
                            }
                            ServerRoomMsg::Pong => {}
                            ServerRoomMsg::Error { message } => {
                                if message.contains("Must join room") {
                                    last_sent_hero = None;
                                    resend_hero_after_join = true;
                                } else {
                                    eprintln!("[synclock-sync] room error: {message}");
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Downloads a slice from an allowlisted URL with strict redirect validation and a hard
    /// `MAX_DIRECT_SLICE_BYTES` (40 MiB) streaming cap before buffering.
    pub async fn download_verified_slice(&self, raw_url: &str) -> Result<Vec<u8>, String> {
        let base_url = self
            .engine
            .settings()
            .server_url
            .trim_end_matches('/')
            .to_string();
        self.download_bounded(raw_url, &base_url, MAX_DIRECT_SLICE_BYTES)
            .await
            .map_err(|e| e.to_legacy_string())
    }

    async fn download_bounded(
        &self,
        raw_url: &str,
        configured_server_url: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, DownloadFailure> {
        let validated_url = validate_download_url_with_mirrors(
            raw_url,
            configured_server_url,
            &self.loopback_gb_mirrors,
        )
        .map_err(DownloadFailure::UnsafeUrl)?;

        let mut resp = self.http.get(validated_url).send().await.map_err(|e| {
            let full_msg = format_reqwest_error(&e);
            if e.is_redirect() || full_msg.contains("blocked redirect") {
                DownloadFailure::BlockedRedirect(full_msg)
            } else {
                DownloadFailure::Transport(full_msg)
            }
        })?;

        if !resp.status().is_success() {
            return Err(DownloadFailure::HttpStatus(resp.status().as_u16()));
        }
        if resp
            .content_length()
            .is_some_and(|len| len > max_bytes as u64)
        {
            return Err(DownloadFailure::Oversized);
        }
        let mut buf = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| DownloadFailure::Transport(format_reqwest_error(&e)))?
        {
            if buf.len().saturating_add(chunk.len()) > max_bytes {
                return Err(DownloadFailure::Oversized);
            }
            buf.extend_from_slice(&chunk);
        }
        Ok(buf)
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
        let tmp = pointer_path.with_extension("sha256.tmp");
        if tokio::fs::write(&tmp, sliced_sha.as_bytes()).await.is_ok() {
            let _ = tokio::fs::rename(&tmp, &pointer_path).await;
        }
    }

    async fn try_apply_from_local_cache(
        &self,
        expected_sha: &str,
        hero_slug: &str,
    ) -> Option<Result<PeerFetchOutcome, PeerDownloadError>> {
        // 1. Direct blob cache (`cache_dir/blobs/<expected_sha>.vpk`), verified against SHA-256 + VPK magic.
        let cached = self.engine.cached_blob_path(expected_sha);
        if cached.exists() {
            match tokio::fs::read(&cached).await {
                Ok(bytes)
                    if bytes.len() <= MAX_DIRECT_SLICE_BYTES
                        && detect_payload_format(&bytes) == PayloadFormat::Vpk
                        && sha256_hex(&bytes) == expected_sha =>
                {
                    return Some(
                        match self
                            .engine
                            .apply_downloaded_peer_mod(hero_slug, expected_sha, &bytes)
                        {
                            Ok(true) => Ok(PeerFetchOutcome {
                                source: PeerFetchSource::LocalCache,
                                applied_sha256: expected_sha.to_string(),
                                archive_entry: None,
                            }),
                            _ => Err(PeerDownloadError::EngineRejected),
                        },
                    );
                }
                _ => {
                    // Self-heal corrupted or truncated disk cache entry before downloading fresh bytes.
                    let _ = tokio::fs::remove_file(&cached).await;
                }
            }
        }

        // 2. Derived slice cache for previously extracted GameBanana ZIP / multi-hero VPKs.
        if let Some(pointer_path) = self.derived_slice_pointer_path(expected_sha, hero_slug)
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
                    return Some(
                        match self
                            .engine
                            .apply_downloaded_peer_mod(hero_slug, &derived_sha, &bytes)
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

    /// Fetches, verifies, and applies a peer mod using the engine's currently configured server URL
    /// (used when the player clicks Trust on an unverified peer mid-match).
    pub async fn fetch_and_apply_peer_mod_default(
        &self,
        hero_slug: &str,
        desc: &HeroModDescriptor,
    ) {
        let base_url = self
            .engine
            .settings()
            .server_url
            .trim_end_matches('/')
            .to_string();
        let _ = self
            .fetch_and_apply_peer_mod_result(&base_url, hero_slug, desc)
            .await;
    }

    async fn fetch_and_apply_peer_mod(
        &self,
        base_url: &str,
        hero_slug: &str,
        desc: &HeroModDescriptor,
    ) {
        let _ = self
            .fetch_and_apply_peer_mod_result(base_url, hero_slug, desc)
            .await;
    }

    /// Ordered source resolution, archive extraction/slicing, validation, and R2 fallback for a
    /// peer mod descriptor. Exposed for integration testing and structured diagnostics.
    pub async fn fetch_and_apply_peer_mod_result(
        &self,
        base_url: &str,
        hero_slug: &str,
        desc: &HeroModDescriptor,
    ) -> Result<PeerFetchOutcome, PeerDownloadError> {
        let Some(expected_sha) = normalize_sha256(&desc.slice_sha256) else {
            self.engine
                .mark_peer_download_failed(hero_slug, "Blocked: Hash Mismatch");
            return Err(PeerDownloadError::InvalidHash(desc.slice_sha256.clone()));
        };

        if let Some(cached_outcome) = self
            .try_apply_from_local_cache(&expected_sha, hero_slug)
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
                self.engine
                    .mark_peer_download_failed(hero_slug, "Blocked: Unsafe URL");
                return Err(PeerDownloadError::UnsafeUrl(reason));
            }
        };

        let primary_is_gb = self.is_gamebanana_url(&validated_primary);
        if !primary_is_gb {
            return self
                .fetch_direct_r2_slice(
                    &primary_url,
                    base_clean,
                    hero_slug,
                    &expected_sha,
                    PeerFetchSource::DirectR2,
                )
                .await;
        }

        // Primary source is GameBanana (direct `.vpk` or `.zip` archive).
        let primary_failure = match self
            .download_bounded(&primary_url, base_clean, MAX_GB_ARCHIVE_BYTES)
            .await
        {
            Ok(raw_bytes) => {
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
                            return match self.engine.apply_downloaded_peer_mod(
                                hero_slug,
                                &applied_sha,
                                &resolved.vpk_bytes,
                            ) {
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
                        self.engine
                            .mark_peer_download_failed(hero_slug, "Blocked: Unsafe Archive");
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
                self.engine
                    .mark_peer_download_failed(hero_slug, "Blocked: Unsafe URL");
                return Err(PeerDownloadError::UnsafeUrl(reason));
            }
            Err(DownloadFailure::BlockedRedirect(reason)) => {
                self.engine
                    .mark_peer_download_failed(hero_slug, "Blocked: Unsafe URL");
                return Err(PeerDownloadError::BlockedRedirect(reason));
            }
            Err(DownloadFailure::Oversized) => PrimaryGbFailure::Oversized,
            Err(DownloadFailure::HttpStatus(code)) => {
                PrimaryGbFailure::Unavailable(format!("GameBanana HTTP {code}"))
            }
            Err(DownloadFailure::Transport(msg)) => PrimaryGbFailure::Unavailable(msg),
        };

        // Automatic R2 fallback when GameBanana failed with a recoverable error (e.g. `.7z`/`.rar`,
        // split multi-chunk VPK, 404/network error, or upstream file hash drift).
        if primary_url != r2_url {
            eprintln!(
                "[synclock-sync] GameBanana download failed for {hero_slug} ({primary_failure:?}); trying R2 fallback {r2_url}"
            );
            match self
                .download_bounded(&r2_url, base_clean, MAX_DIRECT_SLICE_BYTES)
                .await
            {
                Ok(r2_bytes) => {
                    if detect_payload_format(&r2_bytes) != PayloadFormat::Vpk {
                        self.engine
                            .mark_peer_download_failed(hero_slug, "Blocked: Corrupt VPK");
                        return Err(PeerDownloadError::CorruptVpk(
                            "R2 fallback payload is not a VPK v2 archive".into(),
                        ));
                    }
                    if sha256_hex(&r2_bytes) != expected_sha {
                        self.engine
                            .mark_peer_download_failed(hero_slug, "Blocked: Hash Mismatch");
                        return Err(PeerDownloadError::HashMismatch);
                    }
                    return match self.engine.apply_downloaded_peer_mod(
                        hero_slug,
                        &expected_sha,
                        &r2_bytes,
                    ) {
                        Ok(true) => Ok(PeerFetchOutcome {
                            source: PeerFetchSource::R2FallbackAfterGameBanana,
                            applied_sha256: expected_sha,
                            archive_entry: None,
                        }),
                        _ => Err(PeerDownloadError::EngineRejected),
                    };
                }
                Err(DownloadFailure::Oversized) => {
                    self.engine
                        .mark_peer_download_failed(hero_slug, "Blocked: Oversized");
                    return Err(PeerDownloadError::Oversized);
                }
                Err(DownloadFailure::BlockedRedirect(reason)) => {
                    self.engine
                        .mark_peer_download_failed(hero_slug, "Blocked: Unsafe URL");
                    return Err(PeerDownloadError::BlockedRedirect(reason));
                }
                Err(_) => {}
            }
        }

        match primary_failure {
            PrimaryGbFailure::HashMismatch => {
                self.engine
                    .mark_peer_download_failed(hero_slug, "Blocked: Hash Mismatch");
                Err(PeerDownloadError::HashMismatch)
            }
            PrimaryGbFailure::Oversized => {
                self.engine
                    .mark_peer_download_failed(hero_slug, "Blocked: Oversized");
                Err(PeerDownloadError::Oversized)
            }
            PrimaryGbFailure::Unavailable(reason) => {
                self.engine
                    .mark_peer_download_failed(hero_slug, "Vanilla fallback");
                Err(PeerDownloadError::Unavailable(reason))
            }
        }
    }

    async fn fetch_direct_r2_slice(
        &self,
        url: &str,
        base_clean: &str,
        hero_slug: &str,
        expected_sha: &str,
        source: PeerFetchSource,
    ) -> Result<PeerFetchOutcome, PeerDownloadError> {
        let buf = match self
            .download_bounded(url, base_clean, MAX_DIRECT_SLICE_BYTES)
            .await
        {
            Ok(b) => b,
            Err(DownloadFailure::Oversized) => {
                self.engine
                    .mark_peer_download_failed(hero_slug, "Blocked: Oversized");
                return Err(PeerDownloadError::Oversized);
            }
            Err(DownloadFailure::UnsafeUrl(reason)) => {
                self.engine
                    .mark_peer_download_failed(hero_slug, "Blocked: Unsafe URL");
                return Err(PeerDownloadError::UnsafeUrl(reason));
            }
            Err(DownloadFailure::BlockedRedirect(reason)) => {
                self.engine
                    .mark_peer_download_failed(hero_slug, "Blocked: Unsafe URL");
                return Err(PeerDownloadError::BlockedRedirect(reason));
            }
            Err(DownloadFailure::HttpStatus(code)) => {
                self.engine
                    .mark_peer_download_failed(hero_slug, "Vanilla fallback");
                return Err(PeerDownloadError::Unavailable(format!("HTTP {code}")));
            }
            Err(DownloadFailure::Transport(msg)) => {
                self.engine
                    .mark_peer_download_failed(hero_slug, "Vanilla fallback");
                return Err(PeerDownloadError::Unavailable(msg));
            }
        };

        if detect_payload_format(&buf) != PayloadFormat::Vpk {
            self.engine
                .mark_peer_download_failed(hero_slug, "Blocked: Corrupt VPK");
            return Err(PeerDownloadError::CorruptVpk(
                "direct slice payload is not a VPK v2 archive".into(),
            ));
        }
        if sha256_hex(&buf) != expected_sha {
            self.engine
                .mark_peer_download_failed(hero_slug, "Blocked: Hash Mismatch");
            return Err(PeerDownloadError::HashMismatch);
        }

        match self
            .engine
            .apply_downloaded_peer_mod(hero_slug, expected_sha, &buf)
        {
            Ok(true) => Ok(PeerFetchOutcome {
                source,
                applied_sha256: expected_sha.to_string(),
                archive_entry: None,
            }),
            _ => Err(PeerDownloadError::EngineRejected),
        }
    }
}
