//! Axum HTTP endpoints and WebSocket upgrade transport.

use std::{path::PathBuf, time::Duration};

use axum::{
    Json, Router,
    extract::{
        OriginalUri, Request, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{
        HeaderMap, HeaderValue, Method, StatusCode,
        header::{CONTENT_TYPE, InvalidHeaderValue, ORIGIN},
    },
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use futures_util::{SinkExt, StreamExt, stream::SplitSink};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tower::Layer;
use tower_http::{
    compression::CompressionLayer,
    cors::{self, CorsLayer},
    services::{ServeDir, ServeFile},
    timeout::TimeoutLayer,
    trace::TraceLayer,
};
use turn_core::{ClientMessage, ServerMessage};
use uuid::Uuid;

use crate::{
    error::{AppError, RoomError},
    registry::GameInfo,
    room::{JoinRequest, JoinResult, RoomManager, SessionRef},
};

/// Per-connection buffer for room-to-client messages. A client that falls
/// this far behind is dropped by the room instead of stalling it.
const WS_OUTBOUND_BUFFER: usize = 64;
const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const CORS_MAX_AGE: Duration = Duration::from_secs(3600);

/// Browser origins allowed to call the HTTP API and open WebSockets.
///
/// # Examples
/// ```
/// use turn_server::ws::AllowedOrigins;
///
/// # fn main() -> Result<(), axum::http::header::InvalidHeaderValue> {
/// assert!(matches!(AllowedOrigins::parse("*")?, AllowedOrigins::Any));
/// let list = AllowedOrigins::parse("https://a.example, https://b.example")?;
/// assert!(matches!(list, AllowedOrigins::List(origins) if origins.len() == 2));
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Default)]
pub enum AllowedOrigins {
    /// Any origin (the default). Safe because no endpoint relies on cookies:
    /// seats are claimed with tokens sent in message bodies.
    #[default]
    Any,
    /// Only these exact origins, e.g. `https://game.example.com`.
    List(Vec<HeaderValue>),
}

impl AllowedOrigins {
    /// Parse a comma-separated origin list. Empty input or `*` means [`AllowedOrigins::Any`].
    ///
    /// # Errors
    /// Returns [`InvalidHeaderValue`] if an origin contains characters not valid in a header.
    pub fn parse(raw: &str) -> Result<Self, InvalidHeaderValue> {
        let origins: Vec<&str> = raw
            .split(',')
            .map(str::trim)
            .filter(|origin| !origin.is_empty())
            .collect();
        if origins.is_empty() || origins.contains(&"*") {
            return Ok(Self::Any);
        }
        origins
            .into_iter()
            .map(HeaderValue::from_str)
            .collect::<Result<Vec<_>, _>>()
            .map(Self::List)
    }

    /// Whether a request with this `Origin` header may proceed. Requests with
    /// no `Origin` (non-browser clients) are always allowed.
    fn allows(&self, origin: Option<&HeaderValue>) -> bool {
        match (self, origin) {
            (Self::Any, _) | (Self::List(_), None) => true,
            (Self::List(list), Some(origin)) => list.contains(origin),
        }
    }

    fn cors_layer(&self) -> CorsLayer {
        let layer = CorsLayer::new()
            .allow_methods([Method::GET, Method::POST])
            .allow_headers([CONTENT_TYPE])
            .max_age(CORS_MAX_AGE);
        match self {
            Self::Any => layer.allow_origin(cors::Any),
            Self::List(list) => layer.allow_origin(list.clone()),
        }
    }
}

/// Shared Axum application state injected into handlers via `State`.
#[derive(Clone)]
pub struct AppState {
    manager: RoomManager,
    allowed_origins: AllowedOrigins,
    static_mounts: Vec<StaticMount>,
}

/// A file or directory served as-is under a URL path (game web UIs, the JS client).
#[derive(Debug, Clone)]
struct StaticMount {
    url_path: String,
    fs_path: PathBuf,
}

impl AppState {
    /// Wrap a [`RoomManager`] inside [`AppState`], allowing any origin.
    #[must_use]
    pub fn new(manager: RoomManager) -> Self {
        Self {
            manager,
            allowed_origins: AllowedOrigins::Any,
            static_mounts: Vec::new(),
        }
    }

    /// Serve `fs_path` under `url_path` (e.g. `"/tictactoe"`). A directory is
    /// served with `index.html` for directory URLs; a file is served at exactly
    /// `url_path`. Paths are checked when the router is built.
    #[must_use]
    pub fn with_static(mut self, url_path: &str, fs_path: impl Into<PathBuf>) -> Self {
        self.static_mounts.push(StaticMount {
            url_path: url_path.trim_end_matches('/').to_string(),
            fs_path: fs_path.into(),
        });
        self
    }

    /// Restrict which browser origins may use the API and WebSocket endpoint.
    #[must_use]
    pub fn with_allowed_origins(mut self, allowed_origins: AllowedOrigins) -> Self {
        self.allowed_origins = allowed_origins;
        self
    }

    /// Access the underlying [`RoomManager`].
    #[must_use]
    pub fn manager(&self) -> &RoomManager {
        &self.manager
    }
}

#[derive(Deserialize)]
struct CreateRoomRequest {
    game_id: String,
    #[serde(default)]
    settings: Option<serde_json::Value>,
}

#[derive(Serialize)]
struct CreateRoomResponse {
    room_id: String,
    game_id: String,
    settings: serde_json::Value,
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
}

#[derive(Serialize)]
struct GamesResponse {
    games: Vec<GameInfo>,
}

/// Build the Axum [`Router`] with HTTP routes, Tower middleware, and `/ws`.
///
/// Exposed in the library crate so integration tests can bind an ephemeral port
/// and exercise the full HTTP + WebSocket stack.
///
/// # Examples
/// ```
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// use turn_server::{
///     registry::GameRegistry,
///     room::{RoomConfig, RoomManager},
///     storage::Storage,
///     ws::{AppState, build_router},
/// };
///
/// let storage = Storage::connect("sqlite::memory:").await?;
/// let manager = RoomManager::new(GameRegistry::new(), storage, RoomConfig::default());
/// let _router = build_router(AppState::new(manager));
/// # Ok(())
/// # }
/// ```
pub fn build_router(state: AppState) -> Router {
    let cors = state.allowed_origins.cors_layer();
    let api_routes = Router::new()
        .route("/health", get(health_handler))
        .route("/games", get(list_games_handler))
        .route("/rooms", post(create_room_handler))
        .layer(CompressionLayer::new())
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            HTTP_REQUEST_TIMEOUT,
        ))
        .layer(cors);

    let mut router = Router::new()
        .merge(api_routes)
        .route("/ws", get(ws_upgrade_handler));

    for mount in &state.static_mounts {
        router = if mount.fs_path.is_file() {
            router.route_service(&mount.url_path, ServeFile::new(&mount.fs_path))
        } else {
            if !mount.fs_path.is_dir() {
                tracing::warn!(path = %mount.fs_path.display(), "static mount path does not exist");
            }
            let prefix = mount.url_path.clone();
            let redirect =
                middleware::from_fn(move |req, next| redirect_to_slash(prefix.clone(), req, next));
            router.nest_service(
                &mount.url_path,
                redirect.layer(ServeDir::new(&mount.fs_path)),
            )
        };
    }

    router.layer(TraceLayer::new_for_http()).with_state(state)
}

/// Redirect `/game` to `/game/` so relative URLs inside `index.html` resolve
/// (a nested router sees both as `/`, so check the original URI).
async fn redirect_to_slash(prefix: String, req: Request, next: Next) -> Response {
    let exact = req
        .extensions()
        .get::<OriginalUri>()
        .is_some_and(|OriginalUri(uri)| uri.path() == prefix);
    if exact {
        Redirect::permanent(&format!("{prefix}/")).into_response()
    } else {
        next.run(req).await
    }
}

async fn health_handler() -> Result<Response, AppError> {
    Ok(axum::response::IntoResponse::into_response((
        StatusCode::OK,
        Json(HealthResponse { status: "ok" }),
    )))
}

async fn list_games_handler(State(state): State<AppState>) -> Result<Response, AppError> {
    let games = state.manager.registry().list_games();
    Ok(axum::response::IntoResponse::into_response((
        StatusCode::OK,
        Json(GamesResponse { games }),
    )))
}

async fn create_room_handler(
    State(state): State<AppState>,
    Json(body): Json<CreateRoomRequest>,
) -> Result<Response, AppError> {
    let room = match state
        .manager
        .create_room(&body.game_id, body.settings)
        .await
    {
        Ok(room) => room,
        Err(RoomError::UnknownGame(game_id)) => {
            return Err(AppError::BadRequest(format!("unknown game_id: {game_id}")));
        }
        Err(RoomError::InvalidSettings(reason)) => return Err(AppError::BadRequest(reason)),
        Err(err) => return Err(AppError::Internal(err)),
    };

    Ok(axum::response::IntoResponse::into_response((
        StatusCode::CREATED,
        Json(CreateRoomResponse {
            room_id: room.room_id,
            game_id: body.game_id,
            settings: room.settings,
        }),
    )))
}

async fn ws_upgrade_handler(
    ws: WebSocketUpgrade,
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Result<Response, AppError> {
    // Browsers do not apply CORS to WebSockets, so check `Origin` explicitly.
    if !state.allowed_origins.allows(headers.get(ORIGIN)) {
        return Err(AppError::Forbidden("origin not allowed".to_string()));
    }
    Ok(ws.on_upgrade(move |socket| handle_socket(socket, state.manager)))
}

/// Sent just before the server closes a socket that its room released
/// (idle eviction, a newer connection for the same seat, or a client too slow
/// to keep up with room broadcasts).
const DETACHED_MESSAGE: &str = "Disconnected from room; reconnect with your player_token";

type WsSink = SplitSink<WebSocket, Message>;

struct ActiveSession {
    room_id: String,
    player_id: String,
    conn_id: Uuid,
    /// Messages from the room actor. It holds the only sender, so `recv`
    /// returning `None` means the room no longer tracks this connection.
    room_rx: mpsc::Receiver<ServerMessage>,
}

async fn handle_socket(socket: WebSocket, manager: RoomManager) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let mut session: Option<ActiveSession> = None;

    loop {
        tokio::select! {
            outbound = recv_from_room(session.as_mut()) => {
                let Some(server_msg) = outbound else {
                    let detached = ServerMessage::Error {
                        message: DETACHED_MESSAGE.to_string(),
                    };
                    let _ = send_json(&mut ws_tx, &detached).await;
                    let _ = ws_tx.send(Message::Close(None)).await;
                    // The room already forgot this connection; skip `disconnect`.
                    session = None;
                    break;
                };
                // `Left`/`Kicked` are the room's last word for this socket.
                let farewell = matches!(server_msg, ServerMessage::Left | ServerMessage::Kicked);
                if send_json(&mut ws_tx, &server_msg).await.is_err() {
                    break;
                }
                if farewell {
                    let _ = ws_tx.send(Message::Close(None)).await;
                    session = None;
                    break;
                }
            }
            inbound = ws_rx.next() => {
                let reply = match inbound {
                    Some(Ok(Message::Text(text))) => {
                        handle_client_text(&text, &manager, &mut session).await
                    }
                    Some(Ok(Message::Binary(_))) => Some(ServerMessage::Error {
                        message: "Binary frames are not supported".to_string(),
                    }),
                    Some(Ok(Message::Ping(bytes))) => {
                        if ws_tx.send(Message::Pong(bytes)).await.is_err() {
                            break;
                        }
                        None
                    }
                    Some(Ok(Message::Pong(_))) => None,
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(err)) => {
                        tracing::debug!(error = %err, "websocket receive error");
                        break;
                    }
                };
                // Replies are written directly rather than queued, so this task
                // never waits on a buffer that only it can drain.
                if let Some(msg) = reply
                    && send_json(&mut ws_tx, &msg).await.is_err()
                {
                    break;
                }
            }
        }
    }

    if let Some(active) = session {
        manager
            .disconnect(&active.room_id, &active.player_id, active.conn_id)
            .await;
    }
}

/// Wait for the next room message, or forever when no room has been joined.
async fn recv_from_room(session: Option<&mut ActiveSession>) -> Option<ServerMessage> {
    match session {
        Some(active) => active.room_rx.recv().await,
        None => std::future::pending().await,
    }
}

async fn send_json(ws_tx: &mut WsSink, msg: &ServerMessage) -> Result<(), axum::Error> {
    match serde_json::to_string(msg) {
        Ok(json) => ws_tx.send(Message::Text(json.into())).await,
        Err(err) => {
            tracing::error!(error = %err, "failed to serialize ServerMessage");
            Ok(())
        }
    }
}

/// Handle one client text frame, returning a direct reply for the client if any.
async fn handle_client_text(
    text: &str,
    manager: &RoomManager,
    session: &mut Option<ActiveSession>,
) -> Option<ServerMessage> {
    let msg: ClientMessage = match serde_json::from_str(text) {
        Ok(parsed) => parsed,
        Err(err) => {
            return Some(ServerMessage::Error {
                message: format!("Invalid message: {err}"),
            });
        }
    };

    match msg {
        ClientMessage::Ping => Some(ServerMessage::Pong),
        ClientMessage::Join {
            room_id,
            player_token,
            name,
        } => {
            if session.is_some() {
                return Some(error_msg("Connection already joined a room"));
            }

            let (room_tx, room_rx) = mpsc::channel(WS_OUTBOUND_BUFFER);
            let req = JoinRequest {
                room_id: room_id.clone(),
                player_token,
                name,
                sender: room_tx,
            };

            match manager.join_room(req).await {
                Ok(JoinResult::Accepted { player_id, conn_id }) => {
                    *session = Some(ActiveSession {
                        room_id,
                        player_id,
                        conn_id,
                        room_rx,
                    });
                    None
                }
                Ok(JoinResult::Rejected(reason)) => Some(ServerMessage::Error { message: reason }),
                Err(RoomError::RoomNotFound(_)) => Some(error_msg("Room not found")),
                Err(err) => {
                    tracing::error!(room_id = %room_id, error = %err, "failed to join room");
                    Some(error_msg("Failed to join room"))
                }
            }
        }
        ClientMessage::StartGame
        | ClientMessage::Action { .. }
        | ClientMessage::Leave
        | ClientMessage::Kick { .. } => {
            let Some(active) = session.as_ref() else {
                return Some(error_msg("Must join a room first"));
            };
            let seat = SessionRef {
                room_id: &active.room_id,
                player_id: &active.player_id,
                conn_id: active.conn_id,
            };
            let sent = match msg {
                ClientMessage::StartGame => manager.send_start_game(&seat).await,
                ClientMessage::Action { payload } => manager.send_action(&seat, payload).await,
                ClientMessage::Leave => manager.send_leave(&seat).await,
                ClientMessage::Kick { player_id } => manager.send_kick(&seat, player_id).await,
                // Unreachable: these variants are handled by the outer match arms.
                ClientMessage::Ping | ClientMessage::Join { .. } => Ok(()),
            };
            match sent {
                Ok(()) => None,
                Err(err) => {
                    tracing::error!(room_id = %active.room_id, error = %err, "failed to deliver command to room");
                    Some(error_msg("Room unavailable"))
                }
            }
        }
    }
}

fn error_msg(message: &str) -> ServerMessage {
    ServerMessage::Error {
        message: message.to_string(),
    }
}
