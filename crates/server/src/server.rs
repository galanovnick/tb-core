//! Process startup: configuration from the environment and [`run`].
//!
//! A deployment binary (see `apps/server`) only builds a [`GameRegistry`] with
//! its games and calls [`run`]; everything else lives here.

use std::{net::SocketAddr, path::PathBuf, str::FromStr, time::Duration};

use thiserror::Error;
use tokio::net::TcpListener;

use crate::{
    error::StorageError,
    registry::GameRegistry,
    room::{RoomConfig, RoomManager},
    storage::Storage,
    ws::{AllowedOrigins, AppState, build_router},
};

/// Errors that stop the server from starting or running.
#[derive(Debug, Error)]
pub enum ServerError {
    /// An environment variable holds a value that cannot be parsed.
    #[error("invalid value for {key}: {value}")]
    InvalidEnv {
        /// Variable name.
        key: &'static str,
        /// Offending value.
        value: String,
    },
    /// The database could not be opened or migrated.
    #[error("database error: {0}")]
    Storage(#[from] StorageError),
    /// Binding the listener or serving connections failed.
    #[error("network error: {0}")]
    Io(#[from] std::io::Error),
}

/// Everything [`run`] needs besides the game registry.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    bind_addr: SocketAddr,
    database_url: String,
    allowed_origins: AllowedOrigins,
    room: RoomConfig,
    static_mounts: Vec<(String, PathBuf)>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: SocketAddr::from(([0, 0, 0, 0], 3000)),
            database_url: "sqlite://turn_core.db".to_string(),
            allowed_origins: AllowedOrigins::Any,
            room: RoomConfig::default(),
            static_mounts: Vec::new(),
        }
    }
}

impl ServerConfig {
    /// Read settings from environment variables, falling back to defaults:
    ///
    /// | Variable | Default |
    /// | :--- | :--- |
    /// | `BIND_ADDR` | `0.0.0.0:3000` |
    /// | `DATABASE_URL` | `sqlite://turn_core.db` |
    /// | `CORS_ALLOWED_ORIGINS` | any origin |
    /// | `ROOM_IDLE_TIMEOUT_SECS` | 300 |
    /// | `ROOM_EMPTY_EVICTION_SECS` | 30 |
    /// | `ROOM_FINISHED_EVICTION_SECS` | 30 |
    ///
    /// # Errors
    /// Returns [`ServerError::InvalidEnv`] if a variable is set but unparsable.
    ///
    /// # Examples
    /// ```
    /// use turn_server::server::ServerConfig;
    ///
    /// let config = ServerConfig::from_env()?.with_database_url("sqlite::memory:");
    /// # Ok::<(), turn_server::server::ServerError>(())
    /// ```
    pub fn from_env() -> Result<Self, ServerError> {
        let defaults = Self::default();
        let room_defaults = RoomConfig::default();
        let allowed_origins = match std::env::var("CORS_ALLOWED_ORIGINS") {
            Ok(raw) => AllowedOrigins::parse(&raw).map_err(|_| ServerError::InvalidEnv {
                key: "CORS_ALLOWED_ORIGINS",
                value: raw,
            })?,
            Err(_) => defaults.allowed_origins,
        };
        Ok(Self {
            bind_addr: env_parse("BIND_ADDR", defaults.bind_addr)?,
            database_url: std::env::var("DATABASE_URL").unwrap_or(defaults.database_url),
            allowed_origins,
            room: RoomConfig {
                idle_timeout: env_secs("ROOM_IDLE_TIMEOUT_SECS", room_defaults.idle_timeout)?,
                empty_eviction_delay: env_secs(
                    "ROOM_EMPTY_EVICTION_SECS",
                    room_defaults.empty_eviction_delay,
                )?,
                finished_eviction_delay: env_secs(
                    "ROOM_FINISHED_EVICTION_SECS",
                    room_defaults.finished_eviction_delay,
                )?,
            },
            static_mounts: Vec::new(),
        })
    }

    /// Listen on `bind_addr` instead.
    #[must_use]
    pub fn with_bind_addr(mut self, bind_addr: SocketAddr) -> Self {
        self.bind_addr = bind_addr;
        self
    }

    /// Use `database_url` (e.g. `sqlite::memory:`) instead.
    #[must_use]
    pub fn with_database_url(mut self, database_url: &str) -> Self {
        self.database_url = database_url.to_string();
        self
    }

    /// Use `room` lifecycle timers instead.
    #[must_use]
    pub fn with_room_config(mut self, room: RoomConfig) -> Self {
        self.room = room;
        self
    }

    /// Serve a static file or directory under `url_path` (see [`AppState::with_static`]).
    #[must_use]
    pub fn with_static(mut self, url_path: &str, fs_path: impl Into<PathBuf>) -> Self {
        self.static_mounts
            .push((url_path.to_string(), fs_path.into()));
        self
    }
}

fn env_parse<T: FromStr>(key: &'static str, default: T) -> Result<T, ServerError> {
    match std::env::var(key) {
        Ok(value) => value
            .parse()
            .map_err(|_| ServerError::InvalidEnv { key, value }),
        Err(_) => Ok(default),
    }
}

fn env_secs(key: &'static str, default: Duration) -> Result<Duration, ServerError> {
    env_parse(key, default.as_secs()).map(Duration::from_secs)
}

/// Open storage, serve HTTP and WebSocket traffic for the games in `registry`,
/// and shut down gracefully on Ctrl+C or SIGTERM.
///
/// # Errors
/// Returns [`ServerError`] if the database cannot be opened, the address
/// cannot be bound, or the server fails while running.
pub async fn run(registry: GameRegistry, config: ServerConfig) -> Result<(), ServerError> {
    let storage = Storage::connect(&config.database_url).await?;
    let manager = RoomManager::new(registry, storage, config.room);

    let mut state = AppState::new(manager).with_allowed_origins(config.allowed_origins);
    for (url_path, fs_path) in config.static_mounts {
        state = state.with_static(&url_path, fs_path);
    }
    let games: Vec<&str> = state
        .manager()
        .registry()
        .list_games()
        .iter()
        .map(|game| game.id)
        .collect();
    let router = build_router(state);

    let listener = TcpListener::bind(config.bind_addr).await?;
    tracing::info!(addr = %listener.local_addr()?, ?games, "turn-server listening");
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::error!(error = %err, "failed to install Ctrl+C handler");
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(err) => {
                tracing::error!(error = %err, "failed to install SIGTERM handler");
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}
