//! Deployable game server: the turn-core engine plus the games it hosts.
//!
//! To add a game: create a crate in `games/`, add it to this crate's
//! `Cargo.toml`, and register it below (plus its web UI, if it has one).
//! Nothing under `crates/` or `web/turn-client/` changes.
//!
//! Server settings come from environment variables (see
//! `turn_server::server::ServerConfig::from_env`). `WEB_ROOT` points at the
//! repository checkout holding the web files; it defaults to this source tree.
//! `CHAOS_PACKS_DIR` points at Word Chaos's language packs; it defaults to
//! `games/chaos/packs` under `WEB_ROOT`.

use std::path::PathBuf;

use anyhow::Context;
use tracing_subscriber::EnvFilter;
use turn_game_chaos::WordChaos;
use turn_game_tictactoe::TicTacToe;
use turn_server::{
    registry::GameRegistry,
    server::{ServerConfig, run},
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // A missing .env file is fine; variables may come from the environment.
    let _ = dotenvy::dotenv();
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("turn_server=info,tower_http=info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let web_root = std::env::var("WEB_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."));
    let packs_dir = std::env::var("CHAOS_PACKS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| web_root.join("games/chaos/packs"));
    // Word Chaos looks its word lists up here, so install them before any
    // room can be created or reloaded.
    let languages = turn_game_chaos::install_packs(&packs_dir).with_context(|| {
        format!(
            "cannot load Word Chaos language packs from {}",
            packs_dir.display()
        )
    })?;
    tracing::info!(?languages, "Word Chaos language packs installed");

    let mut registry = GameRegistry::new();
    registry.register::<TicTacToe>();
    registry.register::<WordChaos>();
    let config = ServerConfig::from_env()
        .context("invalid server configuration")?
        .with_static(
            "/client/turn-client.js",
            web_root.join("web/turn-client/turn-client.js"),
        )
        .with_static("/tictactoe", web_root.join("games/tictactoe/web"))
        .with_static("/chaos", web_root.join("games/chaos/web"));

    run(registry, config).await.context("server failed")
}
