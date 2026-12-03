//! Core game contract traits and outcome types.

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::time::Timestamp;

/// One player's final placement in a [`GameOutcome::Ranked`] result.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Standing {
    /// Seat identifier (e.g., `"p1"`).
    pub player_id: String,
    /// Placement, starting at 1. Tied players share a rank.
    pub rank: u32,
    /// Final score, for games that keep one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<i64>,
}

/// Final result of a completed match.
///
/// Serialized using an adjacent tag (`type` and optional `data`) so JSON
/// payloads stay uniform across all result kinds.
///
/// # Examples
/// ```
/// use turn_core::{GameOutcome, Standing};
///
/// let outcome = GameOutcome::Winner("p1".to_string());
/// let json = serde_json::to_string(&outcome).expect("GameOutcome serialization is infallible");
/// assert_eq!(json, r#"{"type":"Winner","data":"p1"}"#);
///
/// let ranked = GameOutcome::Ranked(vec![
///     Standing { player_id: "p2".into(), rank: 1, score: Some(30) },
///     Standing { player_id: "p1".into(), rank: 2, score: None },
/// ]);
/// let json = serde_json::to_string(&ranked).expect("GameOutcome serialization is infallible");
/// assert_eq!(
///     json,
///     r#"{"type":"Ranked","data":[{"player_id":"p2","rank":1,"score":30},{"player_id":"p1","rank":2}]}"#
/// );
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", content = "data")]
pub enum GameOutcome {
    /// A single player won the match (stores `player_id`).
    Winner(String),
    /// Multiple players won the match (team win or tied first place).
    Winners(Vec<String>),
    /// Match ended with no winner (e.g., stalemate or full board).
    Draw,
    /// Full placements (1st, 2nd, ...) with optional scores, best first.
    Ranked(Vec<Standing>),
}

/// Pure, deterministic rules contract implemented by every turn-based game.
///
/// Implementations hold no I/O or networking state. The server drives the
/// match: it validates and applies actions, projects per-player views, checks
/// for an outcome, and fires deadlines. Any time-dependent logic receives the
/// current time as a [`Timestamp`] argument instead of reading the clock.
///
/// Only the methods without a default are required. A game with no options
/// uses `type Settings = ();`; a game with no timers ignores the `now`
/// arguments and keeps the default [`Game::deadline`].
///
/// # Examples
/// ```
/// use serde::{Deserialize, Serialize};
/// use turn_core::{Game, GameOutcome, Timestamp};
///
/// struct CounterGame;
///
/// #[derive(Serialize, Deserialize, Default)]
/// #[serde(default)]
/// struct CounterSettings {
///     target: u32,
/// }
///
/// #[derive(Serialize, Deserialize)]
/// struct CounterState {
///     players: Vec<String>,
///     target: u32,
///     count: u32,
/// }
///
/// #[derive(Deserialize)]
/// struct AddAction {
///     amount: u32,
/// }
///
/// impl Game for CounterGame {
///     type Settings = CounterSettings;
///     type State = CounterState;
///     type Action = AddAction;
///     type View = u32;
///
///     fn id() -> &'static str { "counter" }
///     fn min_players() -> usize { 1 }
///     fn max_players() -> usize { 2 }
///
///     fn validate_settings(settings: &Self::Settings) -> Result<(), String> {
///         if settings.target > 100 { Err("target must be at most 100".into()) } else { Ok(()) }
///     }
///
///     fn initial_state(
///         players: &[String],
///         settings: &Self::Settings,
///         _seed: u64,
///         _now: Timestamp,
///     ) -> Self::State {
///         let target = if settings.target == 0 { 10 } else { settings.target };
///         CounterState { players: players.to_vec(), target, count: 0 }
///     }
///
///     fn validate(_state: &Self::State, _player_id: &str, action: &Self::Action) -> Result<(), String> {
///         if action.amount == 0 { Err("amount must be positive".into()) } else { Ok(()) }
///     }
///
///     fn apply(state: &mut Self::State, _player_id: &str, action: Self::Action, _now: Timestamp) {
///         state.count += action.amount;
///     }
///
///     fn player_view(state: &Self::State, _player_id: &str) -> Self::View {
///         state.count
///     }
///
///     fn outcome(state: &Self::State) -> Option<GameOutcome> {
///         (state.count >= state.target).then(|| GameOutcome::Winner(state.players[0].clone()))
///     }
/// }
///
/// let now = Timestamp::from_millis(0);
/// let settings = CounterSettings::default();
/// let mut state = CounterGame::initial_state(&["p1".to_string()], &settings, 42, now);
/// assert!(CounterGame::validate(&state, "p1", &AddAction { amount: 5 }).is_ok());
/// CounterGame::apply(&mut state, "p1", AddAction { amount: 10 }, now);
/// assert_eq!(CounterGame::player_view(&state, "p1"), 10);
/// assert_eq!(CounterGame::outcome(&state), Some(GameOutcome::Winner("p1".to_string())));
/// ```
pub trait Game: Send + Sync + 'static {
    /// Per-room options chosen when the room is created (board size, variant,
    /// turn timer, ...). Rooms created without settings get `Default::default()`.
    /// Use `()` for games without options.
    type Settings: Serialize + DeserializeOwned + Default + Send + Sync;
    /// Authoritative game state persisted between turns.
    type State: Serialize + DeserializeOwned + Send + Sync;
    /// Player-submitted move or command payload.
    type Action: DeserializeOwned + Send;
    /// Filtered state projection sent to a single player (hiding secret info).
    type View: Serialize;

    /// Unique identifier used to register and look up this game type.
    fn id() -> &'static str;

    /// Minimum number of seated players required to start a match.
    fn min_players() -> usize;

    /// Maximum number of seated players allowed in a room.
    fn max_players() -> usize;

    /// Check room settings before the room is created.
    ///
    /// # Errors
    /// Returns a human-readable reason; the room is not created. The default
    /// accepts any settings that deserialize.
    fn validate_settings(_settings: &Self::Settings) -> Result<(), String> {
        Ok(())
    }

    /// Build the initial authoritative state for the seated `players`.
    ///
    /// `seed` is random per match; store it (or an RNG built from it) in the
    /// state if the game needs randomness later. `now` is the start time.
    fn initial_state(
        players: &[String],
        settings: &Self::Settings,
        seed: u64,
        now: Timestamp,
    ) -> Self::State;

    /// Validate whether `action` is legal for `player_id` in the current `state`.
    ///
    /// # Errors
    /// Returns a human-readable `Err(String)` explaining why the action was rejected.
    fn validate(state: &Self::State, player_id: &str, action: &Self::Action) -> Result<(), String>;

    /// Mutate the authoritative `state` with a previously validated `action`,
    /// made at time `now`.
    fn apply(state: &mut Self::State, player_id: &str, action: Self::Action, now: Timestamp);

    /// Project `state` into a player-specific view, hiding information secret to `player_id`.
    fn player_view(state: &Self::State, player_id: &str) -> Self::View;

    /// Inspect `state` and return `Some(GameOutcome)` when the match ends, or `None` if active.
    fn outcome(state: &Self::State) -> Option<GameOutcome>;

    /// Update `state` after `player_id` forfeits (leaves or is kicked) mid-match at `now`.
    ///
    /// The server already rejects further actions from a forfeited player and
    /// ends the match when one or zero non-forfeited players remain (the last
    /// one wins). So two-player games can keep this default no-op; games with
    /// more players should override it to skip the forfeited player's turns
    /// and may return an outcome of their own via [`Game::outcome`].
    fn forfeit(_state: &mut Self::State, _player_id: &str, _now: Timestamp) {}

    /// The next time the server must call [`Game::on_deadline`], if any.
    ///
    /// Return the deadline stored in your state (for example, when the current
    /// turn times out). The server re-reads it after every change, and also
    /// after a room is reloaded, so overdue deadlines fire as soon as anyone
    /// reconnects. The default is `None`: no timers.
    fn deadline(_state: &Self::State) -> Option<Timestamp> {
        None
    }

    /// Handle a deadline that came due at `due` (the value [`Game::deadline`]
    /// returned, not the time the server got around to it), so chained timers
    /// stay exact even when several fire at once after a reload.
    ///
    /// Must move [`Game::deadline`] past `due` or clear it, otherwise the server
    /// logs an error and stops firing it.
    fn on_deadline(_state: &mut Self::State, _due: Timestamp) {}
}
