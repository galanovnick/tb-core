//! Development server hosting one tiny demo game, for exercising web clients.
//!
//! Run with `cargo run -p turn-server --example dev_server`, then open
//! `web/turn-client/playground.html` (served by any static file server).
//!
//! The demo game, `race21`: players take turns adding 1, 2 or 3 to a shared
//! total; whoever brings it to exactly 21 wins. Actions look like `{"add": 2}`.

use std::{net::SocketAddr, time::Duration};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use turn_core::{Game, GameOutcome, Timestamp};
use turn_server::{
    registry::GameRegistry,
    room::RoomConfig,
    server::{ServerConfig, run},
};

const TARGET: u32 = 21;

struct Race21;

#[derive(Serialize, Deserialize)]
struct RaceState {
    players: Vec<String>,
    forfeited: Vec<String>,
    turn: usize,
    total: u32,
    winner: Option<String>,
}

impl RaceState {
    fn advance_turn(&mut self) {
        for _ in 0..self.players.len() {
            self.turn = (self.turn + 1) % self.players.len();
            if !self.forfeited.contains(&self.players[self.turn]) {
                return;
            }
        }
    }
}

#[derive(Deserialize)]
struct RaceAction {
    add: u32,
}

#[derive(Serialize)]
struct RaceView {
    total: u32,
    target: u32,
    current_turn: String,
    your_turn: bool,
}

impl Game for Race21 {
    type Settings = ();
    type State = RaceState;
    type Action = RaceAction;
    type View = RaceView;

    fn id() -> &'static str {
        "race21"
    }

    fn min_players() -> usize {
        2
    }

    fn max_players() -> usize {
        4
    }

    fn initial_state(
        players: &[String],
        _settings: &Self::Settings,
        _seed: u64,
        _now: Timestamp,
    ) -> Self::State {
        RaceState {
            players: players.to_vec(),
            forfeited: Vec::new(),
            turn: 0,
            total: 0,
            winner: None,
        }
    }

    fn validate(state: &Self::State, player_id: &str, action: &Self::Action) -> Result<(), String> {
        if state.players[state.turn] != player_id {
            return Err("Not your turn".to_string());
        }
        if !(1..=3).contains(&action.add) {
            return Err("You must add 1, 2 or 3".to_string());
        }
        if state.total + action.add > TARGET {
            return Err(format!("Total cannot exceed {TARGET}"));
        }
        Ok(())
    }

    fn apply(state: &mut Self::State, player_id: &str, action: Self::Action, _now: Timestamp) {
        state.total += action.add;
        if state.total == TARGET {
            state.winner = Some(player_id.to_string());
        } else {
            state.advance_turn();
        }
    }

    fn player_view(state: &Self::State, player_id: &str) -> Self::View {
        let current = state.players[state.turn].clone();
        RaceView {
            total: state.total,
            target: TARGET,
            your_turn: current == player_id,
            current_turn: current,
        }
    }

    fn outcome(state: &Self::State) -> Option<GameOutcome> {
        state.winner.clone().map(GameOutcome::Winner)
    }

    fn forfeit(state: &mut Self::State, player_id: &str, _now: Timestamp) {
        state.forfeited.push(player_id.to_string());
        if state.players[state.turn] == player_id {
            state.advance_turn();
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter("turn_server=info,tower_http=info")
        .init();

    let bind_addr: SocketAddr = std::env::var("BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:3000".to_string())
        .parse()
        .context("invalid BIND_ADDR socket address")?;

    let mut registry = GameRegistry::new();
    registry.register::<Race21>();
    // In-memory database: every restart starts clean. Any origin is allowed.
    let config = ServerConfig::default()
        .with_bind_addr(bind_addr)
        .with_database_url("sqlite::memory:")
        .with_room_config(RoomConfig {
            idle_timeout: Duration::from_secs(600),
            ..RoomConfig::default()
        });
    run(registry, config).await.context("dev server failed")
}
