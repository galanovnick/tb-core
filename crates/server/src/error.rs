//! Error types for the game server, persistence layer, and HTTP API.

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;
use thiserror::Error;

/// Errors raised while serializing or deserializing type-erased game state or views.
#[derive(Debug, Error)]
pub enum GameCodecError {
    /// Failed to serialize `Game::State` into JSON.
    #[error("failed to serialize game state: {0}")]
    SerializeState(serde_json::Error),
    /// Failed to deserialize `Game::State` from stored JSON.
    #[error("failed to deserialize game state: {0}")]
    DeserializeState(serde_json::Error),
    /// Failed to serialize `Game::View` into JSON.
    #[error("failed to serialize player view: {0}")]
    SerializeView(serde_json::Error),
    /// Failed to serialize `Game::Settings` into JSON.
    #[error("failed to serialize game settings: {0}")]
    SerializeSettings(serde_json::Error),
    /// Failed to deserialize stored `Game::Settings`.
    #[error("failed to deserialize game settings: {0}")]
    DeserializeSettings(serde_json::Error),
}

/// Errors raised while parsing room settings supplied by a client.
#[derive(Debug, Error)]
pub enum SettingsError {
    /// Settings were malformed or rejected by `Game::validate_settings`.
    #[error("{0}")]
    Invalid(String),
    /// Valid settings failed to re-serialize.
    #[error(transparent)]
    Codec(#[from] GameCodecError),
}

/// Errors raised by the SQLite persistence layer.
#[derive(Debug, Error)]
pub enum StorageError {
    /// Underlying `sqlx` database error.
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    /// Stored room status string did not match a valid [`crate::storage::RoomStatus`].
    #[error("invalid stored room status: {0}")]
    InvalidStatus(String),
    /// Failed to serialize or deserialize stored JSON columns.
    #[error("stored JSON codec error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Errors raised while managing or interacting with rooms.
#[derive(Debug, Error)]
pub enum RoomError {
    /// Requested `game_id` is not registered in the [`crate::registry::GameRegistry`].
    #[error("unknown game id: {0}")]
    UnknownGame(String),
    /// Room settings were rejected (client-facing reason).
    #[error("{0}")]
    InvalidSettings(String),
    /// Requested `room_id` does not exist in memory or persistent storage.
    #[error("room not found: {0}")]
    RoomNotFound(String),
    /// Storage failure while loading, creating, or persisting a room.
    #[error("room persistence error: {0}")]
    Storage(#[from] StorageError),
    /// Codec failure inside the type-erased game wrapper.
    #[error("game codec error: {0}")]
    Codec(#[from] GameCodecError),
    /// Room actor shut down unexpectedly before replying.
    #[error("room actor unavailable")]
    ActorUnavailable,
}

/// HTTP handler error type converted into JSON responses by Axum.
#[derive(Debug, Error)]
pub enum AppError {
    /// Client supplied an unknown `game_id` or invalid input.
    #[error("{0}")]
    BadRequest(String),
    /// Requested resource was not found.
    #[error("{0}")]
    NotFound(String),
    /// Request came from a browser origin that is not allowed.
    #[error("{0}")]
    Forbidden(String),
    /// Internal persistence or actor failure.
    #[error("internal server error")]
    Internal(#[from] RoomError),
}

#[derive(Serialize)]
struct ErrorBody {
    error: String,
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, message) = match &self {
            Self::BadRequest(msg) => (StatusCode::BAD_REQUEST, msg.clone()),
            Self::NotFound(msg) => (StatusCode::NOT_FOUND, msg.clone()),
            Self::Forbidden(msg) => (StatusCode::FORBIDDEN, msg.clone()),
            Self::Internal(err) => {
                tracing::error!(error = %err, "request failed with internal error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal server error".to_string(),
                )
            }
        };

        (status, Json(ErrorBody { error: message })).into_response()
    }
}
