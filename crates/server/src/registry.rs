//! Type-erased game wrapper (`DynGame`) and dynamic game factory registry.

use std::{collections::HashMap, marker::PhantomData, sync::Arc};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use turn_core::{Game, GameOutcome, Timestamp};

use crate::error::{GameCodecError, SettingsError};

/// Result of attempting to validate and apply a player action via [`DynGame`].
#[derive(Debug)]
pub enum ActionOutcome {
    /// Action was valid and produced an updated serialized `Game::State`.
    Applied(Value),
    /// Action was malformed or rejected by `Game::validate`.
    Rejected(String),
}

/// Object-safe, JSON-based adapter over [`turn_core::Game`].
///
/// Because [`Game`] has associated types (`Settings`, `State`, `Action`, `View`),
/// it cannot be used as a trait object directly. `DynGame` erases those concrete
/// types into `serde_json::Value` so a single room actor can host any game.
pub trait DynGame: Send + Sync {
    /// Unique identifier of the underlying game.
    fn id(&self) -> &'static str;

    /// Minimum number of seated players required to start a match.
    fn min_players(&self) -> usize;

    /// Maximum number of seated players allowed in a room.
    fn max_players(&self) -> usize;

    /// Serialized `Game::Settings::default()`, shown to clients as a starting point.
    ///
    /// # Errors
    /// Returns [`GameCodecError::SerializeSettings`] if the settings fail to serialize.
    fn default_settings(&self) -> Result<Value, GameCodecError>;

    /// Deserialize and validate client-supplied settings, returning them in
    /// canonical form (defaults filled in). `None` or `null` means defaults.
    ///
    /// # Errors
    /// Returns [`SettingsError::Invalid`] with a client-facing reason when the
    /// settings do not deserialize or `Game::validate_settings` rejects them.
    fn parse_settings(&self, raw: Option<Value>) -> Result<Value, SettingsError>;

    /// Build and serialize the initial authoritative state for `players`.
    ///
    /// # Errors
    /// Returns [`GameCodecError`] if the stored settings fail to deserialize or
    /// the state fails to serialize.
    fn initial_state(
        &self,
        players: &[String],
        settings: &Value,
        seed: u64,
        now: Timestamp,
    ) -> Result<Value, GameCodecError>;

    /// Deserialize `state_json` and `action_json`, run `Game::validate`, and if
    /// valid run `Game::apply` at `now` and return the serialized next state.
    ///
    /// Malformed action payloads return `Ok(ActionOutcome::Rejected(_))` so the
    /// room can notify the sender without crashing the match.
    ///
    /// # Errors
    /// Returns [`GameCodecError`] if the authoritative state itself cannot be
    /// deserialized or re-serialized.
    fn apply_action(
        &self,
        state_json: &Value,
        player_id: &str,
        action_json: Value,
        now: Timestamp,
    ) -> Result<ActionOutcome, GameCodecError>;

    /// Project the authoritative `state_json` into a serialized `Game::View` for `player_id`.
    ///
    /// # Errors
    /// Returns [`GameCodecError`] if deserializing state or serializing the view fails.
    fn player_view(&self, state_json: &Value, player_id: &str) -> Result<Value, GameCodecError>;

    /// Check whether the serialized `state_json` has reached a terminal [`GameOutcome`].
    ///
    /// # Errors
    /// Returns [`GameCodecError::DeserializeState`] if `state_json` is invalid.
    fn outcome(&self, state_json: &Value) -> Result<Option<GameOutcome>, GameCodecError>;

    /// Run `Game::forfeit` for `player_id` at `now` and return the serialized next state.
    ///
    /// # Errors
    /// Returns [`GameCodecError`] if the state cannot be deserialized or re-serialized.
    fn forfeit(
        &self,
        state_json: &Value,
        player_id: &str,
        now: Timestamp,
    ) -> Result<Value, GameCodecError>;

    /// Return `Game::deadline` for the serialized state.
    ///
    /// # Errors
    /// Returns [`GameCodecError::DeserializeState`] if `state_json` is invalid.
    fn deadline(&self, state_json: &Value) -> Result<Option<Timestamp>, GameCodecError>;

    /// Run `Game::on_deadline` for a deadline due at `due`, returning the next state.
    ///
    /// # Errors
    /// Returns [`GameCodecError`] if the state cannot be deserialized or re-serialized.
    fn on_deadline(&self, state_json: &Value, due: Timestamp) -> Result<Value, GameCodecError>;
}

/// Zero-sized wrapper adapting any `G: Game` into [`DynGame`].
///
/// Uses `fn() -> G` inside `PhantomData` so `BoxedGame<G>` is `Send + Sync`
/// regardless of `G`'s own variance.
#[derive(Debug)]
pub struct BoxedGame<G> {
    _marker: PhantomData<fn() -> G>,
}

impl<G> Default for BoxedGame<G> {
    fn default() -> Self {
        Self::new()
    }
}

impl<G> BoxedGame<G> {
    /// Construct a new type-erased wrapper for `G`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            _marker: PhantomData,
        }
    }
}

fn decode_state<G: Game>(state_json: &Value) -> Result<G::State, GameCodecError> {
    G::State::deserialize(state_json).map_err(GameCodecError::DeserializeState)
}

fn encode_state<G: Game>(state: &G::State) -> Result<Value, GameCodecError> {
    serde_json::to_value(state).map_err(GameCodecError::SerializeState)
}

impl<G: Game> DynGame for BoxedGame<G> {
    fn id(&self) -> &'static str {
        G::id()
    }

    fn min_players(&self) -> usize {
        G::min_players()
    }

    fn max_players(&self) -> usize {
        G::max_players()
    }

    fn default_settings(&self) -> Result<Value, GameCodecError> {
        serde_json::to_value(G::Settings::default()).map_err(GameCodecError::SerializeSettings)
    }

    fn parse_settings(&self, raw: Option<Value>) -> Result<Value, SettingsError> {
        let settings = match raw {
            None | Some(Value::Null) => G::Settings::default(),
            Some(value) => serde_json::from_value(value)
                .map_err(|err| SettingsError::Invalid(format!("invalid settings: {err}")))?,
        };
        G::validate_settings(&settings).map_err(SettingsError::Invalid)?;
        serde_json::to_value(settings)
            .map_err(|err| SettingsError::Codec(GameCodecError::SerializeSettings(err)))
    }

    fn initial_state(
        &self,
        players: &[String],
        settings: &Value,
        seed: u64,
        now: Timestamp,
    ) -> Result<Value, GameCodecError> {
        // Older rooms stored no settings (`null`); treat that as the defaults.
        let settings: G::Settings = if settings.is_null() {
            G::Settings::default()
        } else {
            G::Settings::deserialize(settings).map_err(GameCodecError::DeserializeSettings)?
        };
        encode_state::<G>(&G::initial_state(players, &settings, seed, now))
    }

    fn apply_action(
        &self,
        state_json: &Value,
        player_id: &str,
        action_json: Value,
        now: Timestamp,
    ) -> Result<ActionOutcome, GameCodecError> {
        let mut state = decode_state::<G>(state_json)?;

        let action: G::Action = match serde_json::from_value(action_json) {
            Ok(action) => action,
            Err(err) => {
                return Ok(ActionOutcome::Rejected(format!(
                    "invalid action payload: {err}"
                )));
            }
        };

        if let Err(reason) = G::validate(&state, player_id, &action) {
            return Ok(ActionOutcome::Rejected(reason));
        }

        G::apply(&mut state, player_id, action, now);
        Ok(ActionOutcome::Applied(encode_state::<G>(&state)?))
    }

    fn player_view(&self, state_json: &Value, player_id: &str) -> Result<Value, GameCodecError> {
        let state = decode_state::<G>(state_json)?;
        serde_json::to_value(G::player_view(&state, player_id))
            .map_err(GameCodecError::SerializeView)
    }

    fn outcome(&self, state_json: &Value) -> Result<Option<GameOutcome>, GameCodecError> {
        Ok(G::outcome(&decode_state::<G>(state_json)?))
    }

    fn forfeit(
        &self,
        state_json: &Value,
        player_id: &str,
        now: Timestamp,
    ) -> Result<Value, GameCodecError> {
        let mut state = decode_state::<G>(state_json)?;
        G::forfeit(&mut state, player_id, now);
        encode_state::<G>(&state)
    }

    fn deadline(&self, state_json: &Value) -> Result<Option<Timestamp>, GameCodecError> {
        Ok(G::deadline(&decode_state::<G>(state_json)?))
    }

    fn on_deadline(&self, state_json: &Value, due: Timestamp) -> Result<Value, GameCodecError> {
        let mut state = decode_state::<G>(state_json)?;
        G::on_deadline(&mut state, due);
        encode_state::<G>(&state)
    }
}

/// Public metadata describing a registered game type.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct GameInfo {
    /// Unique game identifier.
    pub id: &'static str,
    /// Minimum players required to start.
    pub min_players: usize,
    /// Maximum players allowed per room.
    pub max_players: usize,
    /// Settings used when a room is created without any.
    pub default_settings: Value,
}

/// Registry mapping `game_id` strings to type-erased [`DynGame`] factories.
///
/// # Examples
/// ```
/// use turn_server::registry::GameRegistry;
///
/// let registry = GameRegistry::new();
/// assert!(registry.list_games().is_empty());
/// ```
#[derive(Clone, Default)]
pub struct GameRegistry {
    games: HashMap<&'static str, Arc<dyn DynGame>>,
}

impl GameRegistry {
    /// Create an empty [`GameRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            games: HashMap::new(),
        }
    }

    /// Register a concrete [`Game`] implementation under `G::id()`.
    ///
    /// Replaces any previously registered game with the same identifier.
    pub fn register<G: Game>(&mut self) {
        self.games.insert(G::id(), Arc::new(BoxedGame::<G>::new()));
    }

    /// Look up a registered game by `id`.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<Arc<dyn DynGame>> {
        self.games.get(id).map(Arc::clone)
    }

    /// Return metadata for all registered games, sorted by `id`.
    #[must_use]
    pub fn list_games(&self) -> Vec<GameInfo> {
        let mut items: Vec<GameInfo> = self
            .games
            .values()
            .map(|game| GameInfo {
                id: game.id(),
                min_players: game.min_players(),
                max_players: game.max_players(),
                default_settings: game.default_settings().unwrap_or(Value::Null),
            })
            .collect();
        items.sort_by_key(|info| info.id);
        items
    }
}
