//! Local loopback bridge server (`127.0.0.1:<port>`) for Deadlock's Panorama Escape menu UI.
//!
//! Answers CORS + Private Network Access (`Access-Control-Allow-Private-Network: true`) so
//! `CitadelHTMLPanel` (`https://.../bridge.html`) can connect cleanly over `ws://127.0.0.1:<port>/ws`
//! or `http://127.0.0.1:<port>/api/*` using the per-session random token.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, options, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;

use crate::config::UiCommand;
use crate::engine::{SynclockEngine, UiCommandEffect};
use crate::sync_client::SyncClient;

const BRIDGE_HTML: &str = include_str!("../../../panorama/bridge-page/bridge.html");

#[derive(Clone)]
pub struct BridgeState {
    pub engine: Arc<SynclockEngine>,
    pub sync_client: SyncClient,
    pub token: String,
    pub shutdown_notify: Option<Arc<tokio::sync::Notify>>,
}

#[derive(Deserialize)]
struct TokenQuery {
    token: Option<String>,
}

pub async fn start_bridge_server(
    engine: Arc<SynclockEngine>,
    sync_client: SyncClient,
    token: String,
    port: u16,
) -> std::io::Result<(SocketAddr, tokio::task::JoinHandle<()>)> {
    start_bridge_server_inner(engine, sync_client, token, port, None).await
}

pub async fn start_bridge_server_with_shutdown(
    engine: Arc<SynclockEngine>,
    sync_client: SyncClient,
    token: String,
    port: u16,
    shutdown_notify: Arc<tokio::sync::Notify>,
) -> std::io::Result<(SocketAddr, tokio::task::JoinHandle<()>)> {
    start_bridge_server_inner(engine, sync_client, token, port, Some(shutdown_notify)).await
}

async fn start_bridge_server_inner(
    engine: Arc<SynclockEngine>,
    sync_client: SyncClient,
    token: String,
    port: u16,
    shutdown_notify: Option<Arc<tokio::sync::Notify>>,
) -> std::io::Result<(SocketAddr, tokio::task::JoinHandle<()>)> {
    let state = BridgeState {
        engine,
        sync_client,
        token,
        shutdown_notify,
    };

    let app = Router::new()
        .route("/health", get(handle_health))
        .route("/bridge.html", get(handle_bridge_html))
        .route("/api/state", get(handle_get_state).options(handle_preflight))
        .route("/api/cmd", post(handle_post_cmd).options(handle_preflight))
        .route("/api/shutdown", post(handle_shutdown).options(handle_preflight))
        .route("/ws", get(handle_ws))
        .route("/{*any}", options(handle_preflight))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    let addr = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((addr, handle))
}

fn with_cors(mut resp: Response) -> Response {
    let headers = resp.headers_mut();
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("Content-Type, Authorization, X-Synclock-Token"),
    );
    headers.insert(
        header::HeaderName::from_static("access-control-allow-private-network"),
        HeaderValue::from_static("true"),
    );
    resp
}

async fn handle_preflight() -> Response {
    with_cors(StatusCode::NO_CONTENT.into_response())
}

async fn handle_health() -> Response {
    with_cors(Json(serde_json::json!({ "ok": true, "service": "synclock-agent" })).into_response())
}

async fn handle_bridge_html() -> Response {
    eprintln!("[synclock-bridge] GET /bridge.html");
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
    with_cors(resp)
}

async fn handle_get_state(
    State(st): State<BridgeState>,
    Query(q): Query<TokenQuery>,
) -> Response {
    if q.token.as_deref() != Some(st.token.as_str()) {
        return with_cors(StatusCode::UNAUTHORIZED.into_response());
    }
    with_cors(Json(st.engine.snapshot()).into_response())
}

async fn handle_shutdown(
    State(st): State<BridgeState>,
    Query(q): Query<TokenQuery>,
) -> Response {
    if q.token.as_deref() != Some(st.token.as_str()) {
        return with_cors(StatusCode::UNAUTHORIZED.into_response());
    }
    if let Some(notify) = &st.shutdown_notify {
        notify.notify_one();
    }
    with_cors(Json(serde_json::json!({ "ok": true })).into_response())
}

async fn handle_post_cmd(
    State(st): State<BridgeState>,
    Query(q): Query<TokenQuery>,
    Json(cmd): Json<UiCommand>,
) -> Response {
    if q.token.as_deref() != Some(st.token.as_str()) {
        return with_cors(StatusCode::UNAUTHORIZED.into_response());
    }
    match st.engine.handle_ui_command(cmd) {
        Ok(effect) => {
            spawn_ui_command_effect(effect, &st.sync_client);
            with_cors(Json(st.engine.snapshot()).into_response())
        }
        Err(e) => with_cors(
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response(),
        ),
    }
}

async fn handle_ws(
    State(st): State<BridgeState>,
    Query(q): Query<TokenQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    if q.token.as_deref() != Some(st.token.as_str()) {
        return with_cors(StatusCode::UNAUTHORIZED.into_response());
    }
    ws.on_upgrade(move |socket| drive_ws(socket, st))
}

async fn drive_ws(socket: WebSocket, st: BridgeState) {
    eprintln!("[synclock-bridge] WebSocket connected from Panorama UI");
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
            Ok(update_json) = ui_rx.recv() => {
                if sender.send(Message::Text(update_json.into())).await.is_err() {
                    break;
                }
            }
            incoming = receiver.next() => {
                let Some(Ok(msg)) = incoming else { break; };
                if let Message::Text(txt) = msg
                    && let Ok(cmd) = serde_json::from_str::<UiCommand>(&txt)
                {
                    match st.engine.handle_ui_command(cmd) {
                        Ok(effect) => {
                            spawn_ui_command_effect(effect, &st.sync_client);
                            let ack = serde_json::json!({
                                "type": "cmd_ack",
                                "ok": true,
                                "soundGen": st.engine.snapshot().sound_gen,
                            })
                            .to_string();
                            let _ = sender.send(Message::Text(ack.into())).await;
                        }
                        Err(e) => {
                            eprintln!("[synclock-bridge] WS command failed: {e}");
                            let ack = serde_json::json!({
                                "type": "cmd_ack",
                                "ok": false,
                                "error": e.to_string(),
                            })
                            .to_string();
                            let _ = sender.send(Message::Text(ack.into())).await;
                        }
                    }
                }
            }
        }
    }
}

fn spawn_ui_command_effect(effect: UiCommandEffect, sync_client: &SyncClient) {
    match effect {
        UiCommandEffect::None => {}
        UiCommandEffect::FlagMod {
            slice_sha256,
            reason,
        } => {
            let client = sync_client.clone();
            tokio::spawn(async move {
                let _ = client.flag_mod(&slice_sha256, &reason).await;
            });
        }
        UiCommandEffect::FetchTrustedPeers(peers) => {
            for (hero_slug, desc) in peers {
                let client = sync_client.clone();
                tokio::spawn(async move {
                    client.fetch_and_apply_peer_mod_default(&hero_slug, &desc).await;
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

#[allow(dead_code)]
fn _method_ref(_m: Method) {}
