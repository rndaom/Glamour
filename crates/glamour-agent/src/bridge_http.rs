//! Local loopback bridge server (`127.0.0.1:<port>`) for Deadlock's Panorama Escape menu UI.
//!
//! Answers origin-restricted CORS + Private Network Access (`Access-Control-Allow-Private-Network: true`)
//! so `CitadelHTMLPanel` (`https://.../bridge.html`) can connect cleanly over `ws://127.0.0.1:<port>/ws`
//! or `http://127.0.0.1:<port>/api/*` using the per-session random token.
//!
//! Security & reliability invariants (AGT-H7, AGT-H8, AGT-C5, PAN-H3, PAN-L6):
//! - Rejects DNS-rebinding `Host` headers (loopback only) and arbitrary browser `Origin` headers
//!   (allowlists only the configured bridge origin + loopback bridge origins; never emits `ACAO: *`).
//! - Authenticates requests via constant-time comparison (`X-Glamour-Token`, `Authorization: Bearer`,
//!   or `?token=`) BEFORE reading/parsing JSON bodies, with 256 KiB HTTP & WS payload caps.
//! - Offloads blocking `GlamourEngine::handle_ui_command` work to `spawn_blocking`.
//! - Recovers cleanly from broadcast `RecvError::Lagged` by pushing a fresh `state_snapshot`.
//! - Supports `?clean=true|false` on `POST /api/shutdown` for Crash Sentinel preservation.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, options, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;

use crate::DEFAULT_PANORAMA_BRIDGE_URL;
use crate::config::UiCommand;
use crate::engine::{GlamourEngine, UiCommandEffect};
use crate::sync_client::SyncClient;

const BRIDGE_HTML: &str = include_str!("../../../panorama/bridge-page/bridge.html");
const MAX_BRIDGE_BODY_BYTES: usize = 256 * 1024;
const MAX_BRIDGE_WS_MESSAGE_BYTES: usize = 256 * 1024;

#[derive(Clone)]
pub struct BridgeState {
    pub engine: Arc<GlamourEngine>,
    pub sync_client: SyncClient,
    pub token: String,
    pub allowed_origins: Arc<Vec<String>>,
    pub shutdown_notify: Option<Arc<tokio::sync::Notify>>,
    pub clean_exit: Option<Arc<AtomicBool>>,
}

#[derive(Deserialize)]
struct TokenQuery {
    token: Option<String>,
}

#[derive(Deserialize)]
struct ShutdownQuery {
    token: Option<String>,
    clean: Option<bool>,
}

/// Extracts `scheme://host[:port]` origin from a URL string (lowercased).
pub fn extract_url_origin(raw_url: &str) -> Option<String> {
    let url = reqwest::Url::parse(raw_url.trim()).ok()?;
    let scheme = url.scheme();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    match url.port() {
        Some(port) => Some(format!("{scheme}://{host}:{port}")),
        None => Some(format!("{scheme}://{host}")),
    }
}

fn build_allowed_origins(port: u16, extra_bridge_urls: &[&str]) -> Vec<String> {
    let mut origins = vec![
        format!("http://127.0.0.1:{port}"),
        format!("http://localhost:{port}"),
        format!("http://[::1]:{port}"),
    ];
    if let Some(default_origin) = extract_url_origin(DEFAULT_PANORAMA_BRIDGE_URL)
        && !origins.iter().any(|o| o.eq_ignore_ascii_case(&default_origin))
    {
        origins.push(default_origin);
    }
    for raw in extra_bridge_urls {
        if let Some(origin) = extract_url_origin(raw)
            && !origins.iter().any(|o| o.eq_ignore_ascii_case(&origin))
        {
            origins.push(origin);
        }
    }
    origins
}

pub async fn start_bridge_server(
    engine: Arc<GlamourEngine>,
    sync_client: SyncClient,
    token: String,
    port: u16,
) -> std::io::Result<(SocketAddr, tokio::task::JoinHandle<()>)> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    start_bridge_server_on_listener(listener, engine, sync_client, token, None, None, None)
}

pub async fn start_bridge_server_with_shutdown(
    engine: Arc<GlamourEngine>,
    sync_client: SyncClient,
    token: String,
    port: u16,
    shutdown_notify: Arc<tokio::sync::Notify>,
) -> std::io::Result<(SocketAddr, tokio::task::JoinHandle<()>)> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    start_bridge_server_on_listener(
        listener,
        engine,
        sync_client,
        token,
        None,
        Some(shutdown_notify),
        None,
    )
}

/// Starts the loopback bridge on a pre-bound `TcpListener` (allowing callers to bind `--bridge-port 0`
/// BEFORE embedding the resolved port into Panorama UI assets), with explicit bridge origin allowlist
/// and Crash Sentinel `clean_exit` flag propagation.
#[allow(clippy::too_many_arguments)]
pub fn start_bridge_server_on_listener(
    listener: tokio::net::TcpListener,
    engine: Arc<GlamourEngine>,
    sync_client: SyncClient,
    token: String,
    bridge_url: Option<&str>,
    shutdown_notify: Option<Arc<tokio::sync::Notify>>,
    clean_exit: Option<Arc<AtomicBool>>,
) -> std::io::Result<(SocketAddr, tokio::task::JoinHandle<()>)> {
    let addr = listener.local_addr()?;
    let mut extras: Vec<&str> = Vec::new();
    let server_url_owned = engine.settings().server_url;
    if let Some(b) = bridge_url {
        extras.push(b);
    }
    if server_url_owned.starts_with("https://") {
        extras.push(&server_url_owned);
    }
    let allowed_origins = Arc::new(build_allowed_origins(addr.port(), &extras));

    let state = BridgeState {
        engine,
        sync_client,
        token,
        allowed_origins,
        shutdown_notify,
        clean_exit,
    };

    let app = Router::new()
        .route("/health", get(handle_health))
        .route("/bridge.html", get(handle_bridge_html))
        .route("/api/state", get(handle_get_state).options(handle_preflight))
        .route("/api/cmd", post(handle_post_cmd).options(handle_preflight))
        .route(
            "/api/shutdown",
            post(handle_shutdown).options(handle_preflight),
        )
        .route("/ws", get(handle_ws))
        .route("/{*any}", options(handle_preflight))
        .layer(DefaultBodyLimit::max(MAX_BRIDGE_BODY_BYTES))
        .with_state(state);

    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((addr, handle))
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn is_valid_loopback_host(headers: &HeaderMap) -> bool {
    let Some(raw) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let host_only = if let Some(rest) = trimmed.strip_prefix('[') {
        match rest.split_once(']') {
            Some((inner, after)) if after.is_empty() || after.starts_with(':') => inner,
            _ => return false,
        }
    } else {
        trimmed.split(':').next().unwrap_or("")
    };
    matches!(
        host_only.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1"
    )
}

fn request_origin(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn is_origin_allowed(origin: &str, allowed_origins: &[String]) -> bool {
    allowed_origins
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(origin))
}

fn extract_auth_token<'a>(headers: &'a HeaderMap, query_token: Option<&'a str>) -> Option<&'a str> {
    for header_name in ["x-glamour-token", "x-synclock-token"] {
        if let Some(hdr) = headers
            .get(header_name)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(hdr);
        }
    }
    if let Some(auth) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        let trimmed = auth.trim();
        if let Some((scheme, val)) = trimmed.split_once(char::is_whitespace)
            && scheme.eq_ignore_ascii_case("bearer")
        {
            let tok = val.trim();
            if !tok.is_empty() {
                return Some(tok);
            }
        }
    }
    query_token.map(str::trim).filter(|s| !s.is_empty())
}

fn is_authenticated(headers: &HeaderMap, query_token: Option<&str>, expected: &str) -> bool {
    extract_auth_token(headers, query_token)
        .is_some_and(|provided| ct_eq(provided.as_bytes(), expected.as_bytes()))
}

fn with_cors(headers: &HeaderMap, allowed_origins: &[String], mut resp: Response) -> Response {
    let resp_headers = resp.headers_mut();
    resp_headers.insert(header::VARY, HeaderValue::from_static("Origin"));
    if let Some(origin) = request_origin(headers)
        && is_origin_allowed(origin, allowed_origins)
        && let Ok(val) = HeaderValue::from_str(origin)
    {
        resp_headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, val);
    }
    resp_headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    resp_headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("Content-Type, Authorization, X-Glamour-Token, X-Synclock-Token"),
    );
    resp_headers.insert(
        header::HeaderName::from_static("access-control-allow-private-network"),
        HeaderValue::from_static("true"),
    );
    resp
}

fn guard_host_and_origin(headers: &HeaderMap, allowed_origins: &[String]) -> Result<(), Response> {
    if !is_valid_loopback_host(headers) {
        return Err(StatusCode::FORBIDDEN.into_response());
    }
    if let Some(origin) = request_origin(headers)
        && !is_origin_allowed(origin, allowed_origins)
    {
        return Err(with_cors(
            headers,
            allowed_origins,
            StatusCode::FORBIDDEN.into_response(),
        ));
    }
    Ok(())
}

async fn handle_preflight(State(st): State<BridgeState>, headers: HeaderMap) -> Response {
    if let Err(resp) = guard_host_and_origin(&headers, &st.allowed_origins) {
        return resp;
    }
    with_cors(
        &headers,
        &st.allowed_origins,
        StatusCode::NO_CONTENT.into_response(),
    )
}

async fn handle_health(State(st): State<BridgeState>, headers: HeaderMap) -> Response {
    if !is_valid_loopback_host(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    with_cors(
        &headers,
        &st.allowed_origins,
        Json(serde_json::json!({ "ok": true, "service": "glamour-agent" })).into_response(),
    )
}

async fn handle_bridge_html(State(st): State<BridgeState>, headers: HeaderMap) -> Response {
    if !is_valid_loopback_host(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    eprintln!("[glamour-bridge] GET /bridge.html");
    let mut resp = (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        )],
        BRIDGE_HTML,
    )
        .into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    with_cors(&headers, &st.allowed_origins, resp)
}

async fn handle_get_state(
    State(st): State<BridgeState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(resp) = guard_host_and_origin(&headers, &st.allowed_origins) {
        return resp;
    }
    if !is_authenticated(&headers, q.token.as_deref(), &st.token) {
        return with_cors(
            &headers,
            &st.allowed_origins,
            StatusCode::UNAUTHORIZED.into_response(),
        );
    }
    with_cors(
        &headers,
        &st.allowed_origins,
        Json(st.engine.snapshot()).into_response(),
    )
}

async fn handle_shutdown(
    State(st): State<BridgeState>,
    headers: HeaderMap,
    Query(q): Query<ShutdownQuery>,
) -> Response {
    if let Err(resp) = guard_host_and_origin(&headers, &st.allowed_origins) {
        return resp;
    }
    if !is_authenticated(&headers, q.token.as_deref(), &st.token) {
        return with_cors(
            &headers,
            &st.allowed_origins,
            StatusCode::UNAUTHORIZED.into_response(),
        );
    }
    if let Some(clean_flag) = &st.clean_exit {
        clean_flag.store(q.clean.unwrap_or(true), Ordering::Release);
    }
    if let Some(notify) = &st.shutdown_notify {
        notify.notify_one();
    }
    with_cors(
        &headers,
        &st.allowed_origins,
        Json(serde_json::json!({ "ok": true })).into_response(),
    )
}

async fn handle_post_cmd(
    State(st): State<BridgeState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    body: Bytes,
) -> Response {
    if let Err(resp) = guard_host_and_origin(&headers, &st.allowed_origins) {
        return resp;
    }
    // Authenticate strictly BEFORE parsing JSON so unauthenticated bad bodies return 401.
    if !is_authenticated(&headers, q.token.as_deref(), &st.token) {
        return with_cors(
            &headers,
            &st.allowed_origins,
            StatusCode::UNAUTHORIZED.into_response(),
        );
    }
    let cmd: UiCommand = match serde_json::from_slice(&body) {
        Ok(c) => c,
        Err(e) => {
            return with_cors(
                &headers,
                &st.allowed_origins,
                (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": format!("Invalid command JSON: {e}") })),
                )
                    .into_response(),
            );
        }
    };

    let engine = Arc::clone(&st.engine);
    let res = tokio::task::spawn_blocking(move || engine.handle_ui_command(cmd)).await;
    match res {
        Ok(Ok(effect)) => {
            spawn_ui_command_effect(effect, &st.sync_client);
            with_cors(
                &headers,
                &st.allowed_origins,
                Json(st.engine.snapshot()).into_response(),
            )
        }
        Ok(Err(e)) => with_cors(
            &headers,
            &st.allowed_origins,
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response(),
        ),
        Err(join_err) => with_cors(
            &headers,
            &st.allowed_origins,
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("command worker failed: {join_err}") })),
            )
                .into_response(),
        ),
    }
}

async fn handle_ws(
    State(st): State<BridgeState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    if let Err(resp) = guard_host_and_origin(&headers, &st.allowed_origins) {
        return resp;
    }
    if !is_authenticated(&headers, q.token.as_deref(), &st.token) {
        return with_cors(
            &headers,
            &st.allowed_origins,
            StatusCode::UNAUTHORIZED.into_response(),
        );
    }
    ws.max_message_size(MAX_BRIDGE_WS_MESSAGE_BYTES)
        .on_upgrade(move |socket| drive_ws(socket, st))
}

async fn drive_ws(socket: WebSocket, st: BridgeState) {
    eprintln!("[glamour-bridge] WebSocket connected from Panorama UI");
    let (mut sender, mut receiver) = socket.split();
    let mut ui_rx = st.engine.subscribe_ui();

    // Send initial snapshot immediately upon connect.
    if let Ok(init) = serde_json::to_string(&serde_json::json!({
        "type": "state_snapshot",
        "data": st.engine.snapshot()
    })) && sender.send(Message::Text(init.into())).await.is_err()
    {
        return;
    }

    loop {
        tokio::select! {
            res = ui_rx.recv() => {
                match res {
                    Ok(update_json) => {
                        if sender.send(Message::Text(update_json.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        eprintln!("[glamour-bridge] WS subscriber lagged by {skipped} update(s); resyncing snapshot");
                        if let Ok(fresh) = serde_json::to_string(&serde_json::json!({
                            "type": "state_snapshot",
                            "data": st.engine.snapshot()
                        })) && sender.send(Message::Text(fresh.into())).await.is_err()
                        {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = receiver.next() => {
                let msg = match incoming {
                    Some(Ok(m)) => m,
                    Some(Err(_)) | None => break,
                };
                match msg {
                    Message::Close(_) => break,
                    Message::Ping(payload) => {
                        if sender.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Message::Pong(_) | Message::Binary(_) => {}
                    Message::Text(txt) => {
                        let cmd = match serde_json::from_str::<UiCommand>(&txt) {
                            Ok(c) => c,
                            Err(e) => {
                                let ack = serde_json::json!({
                                    "type": "cmd_ack",
                                    "ok": false,
                                    "error": format!("Invalid command JSON: {e}"),
                                })
                                .to_string();
                                if sender.send(Message::Text(ack.into())).await.is_err() {
                                    break;
                                }
                                continue;
                            }
                        };
                        let engine = Arc::clone(&st.engine);
                        let res = tokio::task::spawn_blocking(move || engine.handle_ui_command(cmd)).await;
                        match res {
                            Ok(Ok(effect)) => {
                                spawn_ui_command_effect(effect, &st.sync_client);
                                let ack = serde_json::json!({
                                    "type": "cmd_ack",
                                    "ok": true,
                                    "soundGen": st.engine.sound_gen(),
                                })
                                .to_string();
                                if sender.send(Message::Text(ack.into())).await.is_err() {
                                    break;
                                }
                            }
                            Ok(Err(e)) => {
                                eprintln!("[glamour-bridge] WS command failed: {e}");
                                let ack = serde_json::json!({
                                    "type": "cmd_ack",
                                    "ok": false,
                                    "error": e.to_string(),
                                })
                                .to_string();
                                if sender.send(Message::Text(ack.into())).await.is_err() {
                                    break;
                                }
                            }
                            Err(join_err) => {
                                eprintln!("[glamour-bridge] WS command worker failed: {join_err}");
                                let ack = serde_json::json!({
                                    "type": "cmd_ack",
                                    "ok": false,
                                    "error": format!("command worker failed: {join_err}"),
                                })
                                .to_string();
                                if sender.send(Message::Text(ack.into())).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn spawn_ui_command_effect(effect: UiCommandEffect, sync_client: &SyncClient) {
    for eff in effect.into_vec() {
        match eff {
            UiCommandEffect::None | UiCommandEffect::Multiple(_) => {}
            UiCommandEffect::FlagMod {
                slice_sha256,
                reason,
            } => {
                let client = sync_client.clone();
                tokio::spawn(async move {
                    if !client.flag_mod(&slice_sha256, &reason).await {
                        eprintln!(
                            "[glamour-bridge] warning: failed to submit flag_mod({}, {reason}) to sync server",
                            crate::identity::short_prefix(&slice_sha256, 12)
                        );
                    }
                });
            }
            UiCommandEffect::FetchTrustedPeers(peers) => {
                for (hero_slug, desc) in peers {
                    let client = sync_client.clone();
                    tokio::spawn(async move {
                        client
                            .fetch_and_apply_peer_mod_default(&hero_slug, &desc)
                            .await;
                    });
                }
            }
            UiCommandEffect::SyncHeroLoadout(hero_slug) => {
                let client = sync_client.clone();
                tokio::spawn(async move {
                    client.sync_hero_loadout(&hero_slug).await;
                });
            }
            UiCommandEffect::SyncAllLocalLoadouts => {
                let client = sync_client.clone();
                tokio::spawn(async move {
                    client.sync_local_loadout_to_registry().await;
                });
            }
        }
    }
}
