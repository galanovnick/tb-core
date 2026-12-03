//! Room actor state machine, seat/token identity, and idle eviction manager.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use dashmap::DashMap;
use serde_json::Value;
use tokio::{
    sync::{Mutex, mpsc, oneshot},
    time::Instant,
};
use turn_core::{GameOutcome, PlayerInfo, ServerMessage, Timestamp};
use uuid::Uuid;

use crate::{
    error::{RoomError, SettingsError},
    registry::{ActionOutcome, DynGame, GameRegistry},
    storage::{PlayerSeat, RoomSnapshot, RoomStatus, Storage},
};

const ROOM_CHANNEL_CAPACITY: usize = 64;
/// Upper bound on deadlines fired in one go (e.g. many missed turn timers
/// after a long eviction), so a misbehaving game cannot spin the actor forever.
const MAX_DEADLINES_PER_CATCH_UP: usize = 10_000;
const ROOM_CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const ROOM_CODE_LEN: usize = 6;

/// Maximum display-name length, in characters.
pub const MAX_NAME_CHARS: usize = 24;

/// Configuration controlling room lifecycle timers.
#[derive(Debug, Clone, Copy)]
pub struct RoomConfig {
    /// Maximum time a room may remain idle before flushing to SQLite and exiting.
    pub idle_timeout: Duration,
    /// Grace period before evicting a room once all seated players disconnect.
    pub empty_eviction_delay: Duration,
    /// Grace period before evicting a room after a match reaches [`RoomStatus::Finished`].
    pub finished_eviction_delay: Duration,
}

impl Default for RoomConfig {
    fn default() -> Self {
        Self {
            idle_timeout: Duration::from_secs(300),
            empty_eviction_delay: Duration::from_secs(30),
            finished_eviction_delay: Duration::from_secs(30),
        }
    }
}

/// Parameters supplied by a WebSocket connection attempting to join a room.
pub struct JoinRequest {
    /// Target room code.
    pub room_id: String,
    /// Optional secret token for reconnecting to an existing seat.
    pub player_token: Option<String>,
    /// Optional display name (validated by the room; see [`MAX_NAME_CHARS`]).
    pub name: Option<String>,
    /// Outbound WebSocket channel for server-to-client messages.
    pub sender: mpsc::Sender<ServerMessage>,
}

/// A newly created room, returned by [`RoomManager::create_room`].
#[derive(Debug, Clone, PartialEq)]
pub struct CreatedRoom {
    /// Room code players use to join.
    pub room_id: String,
    /// Canonical settings (defaults filled in).
    pub settings: Value,
}

/// Identifies an admitted connection when forwarding its commands to a room.
#[derive(Debug, Clone, Copy)]
pub struct SessionRef<'a> {
    /// Room the connection joined.
    pub room_id: &'a str,
    /// Seat the connection controls.
    pub player_id: &'a str,
    /// Connection identifier returned in [`JoinResult::Accepted`].
    pub conn_id: Uuid,
}

/// Result returned by [`RoomManager::join_room`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JoinResult {
    /// Connection was admitted to a seat inside the room.
    Accepted {
        /// Assigned or reclaimed player ID (e.g., `"p1"`).
        player_id: String,
        /// Unique identifier for this WebSocket connection instance.
        conn_id: Uuid,
    },
    /// Room rejected the join request with a client-facing reason.
    Rejected(String),
}

#[derive(Clone)]
struct RoomHandle {
    actor_id: Uuid,
    tx: mpsc::Sender<RoomCommand>,
}

struct ConnectedClient {
    conn_id: Uuid,
    tx: mpsc::Sender<ServerMessage>,
}

enum RoomCommand {
    Join {
        player_token: Option<String>,
        join: JoinCommand,
    },
    StartGame {
        player_id: String,
        conn_id: Uuid,
    },
    Action {
        player_id: String,
        conn_id: Uuid,
        payload: Value,
    },
    Leave {
        player_id: String,
        conn_id: Uuid,
    },
    Kick {
        player_id: String,
        conn_id: Uuid,
        target: String,
    },
    Disconnect {
        player_id: String,
        conn_id: Uuid,
    },
}

/// Fields shared by new-seat and reconnect joins.
struct JoinCommand {
    conn_id: Uuid,
    name: Option<String>,
    sender: mpsc::Sender<ServerMessage>,
    reply: oneshot::Sender<JoinResult>,
}

/// Coordinates active room actors in memory and reloads evicted rooms from SQLite.
#[derive(Clone)]
pub struct RoomManager {
    registry: GameRegistry,
    storage: Storage,
    rooms: Arc<DashMap<String, RoomHandle>>,
    load_locks: Arc<DashMap<String, Arc<Mutex<()>>>>,
    config: RoomConfig,
}

impl RoomManager {
    /// Create a new [`RoomManager`] backed by `registry`, `storage`, and `config`.
    #[must_use]
    pub fn new(registry: GameRegistry, storage: Storage, config: RoomConfig) -> Self {
        Self {
            registry,
            storage,
            rooms: Arc::new(DashMap::new()),
            load_locks: Arc::new(DashMap::new()),
            config,
        }
    }

    /// Access the registered games catalog.
    #[must_use]
    pub fn registry(&self) -> &GameRegistry {
        &self.registry
    }

    /// Return the number of room actors currently resident in memory.
    #[must_use]
    pub fn active_room_count(&self) -> usize {
        self.rooms.len()
    }

    /// Check whether `room_id` currently has a live actor in memory.
    #[must_use]
    pub fn is_room_in_memory(&self, room_id: &str) -> bool {
        self.rooms.contains_key(room_id)
    }

    #[cfg(test)]
    pub(crate) fn load_lock_count(&self) -> usize {
        self.load_locks.len()
    }

    /// Create and persist a new lobby room for `game_id` with optional
    /// `settings` (JSON for the game's `Settings`; `None` means defaults).
    ///
    /// # Errors
    /// Returns [`RoomError::UnknownGame`] if `game_id` is not registered,
    /// [`RoomError::InvalidSettings`] if the game rejects `settings`, or
    /// [`RoomError::Storage`] if persisting the room fails.
    pub async fn create_room(
        &self,
        game_id: &str,
        settings: Option<Value>,
    ) -> Result<CreatedRoom, RoomError> {
        let game = self
            .registry
            .get(game_id)
            .ok_or_else(|| RoomError::UnknownGame(game_id.to_string()))?;
        let settings = game.parse_settings(settings).map_err(|err| match err {
            SettingsError::Invalid(reason) => RoomError::InvalidSettings(reason),
            SettingsError::Codec(codec) => RoomError::Codec(codec),
        })?;

        let now = now_unix_secs();
        loop {
            let candidate = generate_room_code();
            if self.rooms.contains_key(&candidate) || self.storage.room_exists(&candidate).await? {
                continue;
            }
            self.storage
                .create_room(&candidate, game_id, &settings, now)
                .await?;
            return Ok(CreatedRoom {
                room_id: candidate,
                settings,
            });
        }
    }

    /// Admit a WebSocket connection into `req.room_id`, loading the room from SQLite
    /// if it was previously evicted.
    ///
    /// # Errors
    /// Returns [`RoomError::RoomNotFound`] if no room exists in memory or SQLite,
    /// or [`RoomError`] if loading or communicating with the actor fails.
    pub async fn join_room(&self, req: JoinRequest) -> Result<JoinResult, RoomError> {
        let JoinRequest {
            room_id,
            player_token,
            name,
            sender,
        } = req;

        for attempt in 0..2 {
            let handle = self.get_or_load_room(&room_id).await?;
            let conn_id = Uuid::new_v4();
            let (reply_tx, reply_rx) = oneshot::channel();
            let cmd = RoomCommand::Join {
                player_token: player_token.clone(),
                join: JoinCommand {
                    conn_id,
                    name: name.clone(),
                    sender: sender.clone(),
                    reply: reply_tx,
                },
            };

            if handle.tx.send(cmd).await.is_err() {
                if attempt == 0 {
                    // Actor exited due to concurrent idle eviction; evict stale handle and reload.
                    self.rooms
                        .remove_if(&room_id, |_, h| h.actor_id == handle.actor_id);
                    continue;
                }
                return Err(RoomError::ActorUnavailable);
            }

            if let Ok(result) = reply_rx.await {
                return Ok(result);
            }

            if attempt == 0 {
                self.rooms
                    .remove_if(&room_id, |_, h| h.actor_id == handle.actor_id);
                continue;
            }
            return Err(RoomError::ActorUnavailable);
        }

        Err(RoomError::ActorUnavailable)
    }

    /// Forward a host `StartGame` command to the room actor.
    ///
    /// # Errors
    /// Returns [`RoomError::RoomNotFound`] or [`RoomError::ActorUnavailable`] if the
    /// room cannot be reached.
    pub async fn send_start_game(&self, session: &SessionRef<'_>) -> Result<(), RoomError> {
        self.send_command(
            session.room_id,
            RoomCommand::StartGame {
                player_id: session.player_id.to_string(),
                conn_id: session.conn_id,
            },
        )
        .await
    }

    /// Forward a player `Action` payload to the room actor.
    ///
    /// # Errors
    /// Returns [`RoomError::RoomNotFound`] or [`RoomError::ActorUnavailable`] if the
    /// room cannot be reached.
    pub async fn send_action(
        &self,
        session: &SessionRef<'_>,
        payload: Value,
    ) -> Result<(), RoomError> {
        self.send_command(
            session.room_id,
            RoomCommand::Action {
                player_id: session.player_id.to_string(),
                conn_id: session.conn_id,
                payload,
            },
        )
        .await
    }

    /// Ask the room to free (lobby) or forfeit (active match) the session's seat.
    ///
    /// # Errors
    /// Returns [`RoomError::RoomNotFound`] or [`RoomError::ActorUnavailable`] if the
    /// room cannot be reached.
    pub async fn send_leave(&self, session: &SessionRef<'_>) -> Result<(), RoomError> {
        self.send_command(
            session.room_id,
            RoomCommand::Leave {
                player_id: session.player_id.to_string(),
                conn_id: session.conn_id,
            },
        )
        .await
    }

    /// Ask the room to kick `target` on behalf of the session's player (host only).
    ///
    /// # Errors
    /// Returns [`RoomError::RoomNotFound`] or [`RoomError::ActorUnavailable`] if the
    /// room cannot be reached.
    pub async fn send_kick(
        &self,
        session: &SessionRef<'_>,
        target: String,
    ) -> Result<(), RoomError> {
        self.send_command(
            session.room_id,
            RoomCommand::Kick {
                player_id: session.player_id.to_string(),
                conn_id: session.conn_id,
                target,
            },
        )
        .await
    }

    async fn send_command(&self, room_id: &str, command: RoomCommand) -> Result<(), RoomError> {
        let handle = self.get_or_load_room(room_id).await?;
        handle
            .tx
            .send(command)
            .await
            .map_err(|_| RoomError::ActorUnavailable)
    }

    /// Notify the room actor that a client WebSocket disconnected.
    pub async fn disconnect(&self, room_id: &str, player_id: &str, conn_id: Uuid) {
        if let Some(handle) = self.rooms.get(room_id).map(|entry| entry.clone()) {
            let _ = handle
                .tx
                .send(RoomCommand::Disconnect {
                    player_id: player_id.to_string(),
                    conn_id,
                })
                .await;
        }
    }

    async fn get_or_load_room(&self, room_id: &str) -> Result<RoomHandle, RoomError> {
        if let Some(handle) = self.rooms.get(room_id) {
            return Ok(handle.clone());
        }

        let lock = self
            .load_locks
            .entry(room_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone();
        let result = {
            let _guard = lock.lock().await;
            self.load_room_locked(room_id).await
        };

        // Remove the lock entry once no other task holds a clone of it, so the map
        // does not grow with every room ID ever requested. `remove_if` runs under
        // the map's shard lock, which `entry()` above also takes, so no task can
        // grab this lock between the count check and the removal.
        drop(lock);
        self.load_locks
            .remove_if(room_id, |_, lock| Arc::strong_count(lock) == 1);
        result
    }

    /// Load `room_id` from SQLite and spawn its actor. Caller must hold the room's load lock.
    async fn load_room_locked(&self, room_id: &str) -> Result<RoomHandle, RoomError> {
        // Re-check after acquiring the per-room lock to avoid duplicate spawns.
        if let Some(handle) = self.rooms.get(room_id) {
            return Ok(handle.clone());
        }

        let snapshot = self
            .storage
            .load_room(room_id)
            .await?
            .ok_or_else(|| RoomError::RoomNotFound(room_id.to_string()))?;

        let game = self
            .registry
            .get(&snapshot.game_id)
            .ok_or_else(|| RoomError::UnknownGame(snapshot.game_id.clone()))?;

        let actor_id = Uuid::new_v4();
        let (tx, rx) = mpsc::channel(ROOM_CHANNEL_CAPACITY);
        let handle = RoomHandle { actor_id, tx };

        let actor = RoomActor::from_snapshot(ActorDeps {
            actor_id,
            snapshot,
            game,
            storage: self.storage.clone(),
            rooms: Arc::clone(&self.rooms),
            config: self.config,
            rx,
        });

        self.rooms.insert(room_id.to_string(), handle.clone());
        tokio::spawn(actor.run());
        Ok(handle)
    }
}

struct ActorDeps {
    actor_id: Uuid,
    snapshot: RoomSnapshot,
    game: Arc<dyn DynGame>,
    storage: Storage,
    rooms: Arc<DashMap<String, RoomHandle>>,
    config: RoomConfig,
    rx: mpsc::Receiver<RoomCommand>,
}

struct RoomActor {
    actor_id: Uuid,
    room_id: String,
    game: Arc<dyn DynGame>,
    settings: Value,
    status: RoomStatus,
    players: Vec<PlayerSeat>,
    connections: HashMap<String, ConnectedClient>,
    state_json: Option<Value>,
    outcome: Option<GameOutcome>,
    storage: Storage,
    rooms: Arc<DashMap<String, RoomHandle>>,
    config: RoomConfig,
    rx: mpsc::Receiver<RoomCommand>,
    last_activity: Instant,
    empty_since: Option<Instant>,
    finished_at: Option<Instant>,
    had_connection: bool,
    /// Next `Game::deadline` while the match is active.
    game_deadline: Option<Timestamp>,
    /// A deadline the game failed to advance; ignored until it changes.
    stalled_deadline: Option<Timestamp>,
}

impl RoomActor {
    fn from_snapshot(deps: ActorDeps) -> Self {
        let now = Instant::now();
        let finished_at = matches!(deps.snapshot.status, RoomStatus::Finished).then_some(now);
        let mut actor = Self {
            actor_id: deps.actor_id,
            room_id: deps.snapshot.room_id,
            game: deps.game,
            settings: deps.snapshot.settings,
            status: deps.snapshot.status,
            players: deps.snapshot.players,
            connections: HashMap::new(),
            state_json: deps.snapshot.state_json,
            outcome: deps.snapshot.outcome,
            storage: deps.storage,
            rooms: deps.rooms,
            config: deps.config,
            rx: deps.rx,
            last_activity: now,
            empty_since: None,
            finished_at,
            had_connection: false,
            game_deadline: None,
            stalled_deadline: None,
        };
        // A reloaded room may have deadlines that came due while it was
        // evicted; `run` fires them straight away.
        actor.refresh_deadline();
        actor
    }

    async fn run(mut self) {
        loop {
            let eviction = sleep_until_opt(self.next_eviction_deadline());
            let game_timer = sleep_until_opt(self.game_deadline.map(instant_for));

            tokio::select! {
                cmd = self.rx.recv() => {
                    match cmd {
                        Some(command) => self.handle_command(command).await,
                        None => break,
                    }
                }
                () = game_timer => self.fire_due_deadlines().await,
                () = eviction => {
                    self.evict().await;
                    break;
                }
            }
        }
    }

    /// When to evict this room, or `None` to stay resident.
    fn next_eviction_deadline(&self) -> Option<Instant> {
        // Keep a timed match with connected players in memory, so their
        // clocks fire on time instead of when someone next reconnects.
        if self.game_deadline.is_some() && !self.connections.is_empty() {
            return None;
        }
        let mut deadline = self.last_activity + self.config.idle_timeout;
        if let Some(empty_since) = self.empty_since {
            let empty_deadline = empty_since + self.config.empty_eviction_delay;
            if empty_deadline < deadline {
                deadline = empty_deadline;
            }
        }
        if let Some(finished_at) = self.finished_at {
            let finished_deadline = finished_at + self.config.finished_eviction_delay;
            if finished_deadline < deadline {
                deadline = finished_deadline;
            }
        }
        Some(deadline)
    }

    /// Re-read `Game::deadline` from the current state.
    fn refresh_deadline(&mut self) {
        self.game_deadline = None;
        if self.status != RoomStatus::Active {
            return;
        }
        let Some(state) = &self.state_json else {
            return;
        };
        match self.game.deadline(state) {
            Ok(deadline) if deadline.is_some() && deadline == self.stalled_deadline => {}
            Ok(deadline) => {
                self.stalled_deadline = None;
                self.game_deadline = deadline;
            }
            Err(err) => {
                tracing::error!(room_id = %self.room_id, error = %err, "codec failure reading deadline");
            }
        }
    }

    /// Fire every deadline that is due, then persist and broadcast once.
    async fn fire_due_deadlines(&mut self) {
        let now = now_timestamp();
        let (Some(mut state), Some(mut due)) = (self.state_json.clone(), self.game_deadline) else {
            return;
        };
        if due > now || self.status != RoomStatus::Active {
            return;
        }

        let mut outcome = None;
        for _ in 0..MAX_DEADLINES_PER_CATCH_UP {
            let next = match self.game.on_deadline(&state, due) {
                Ok(next) => next,
                Err(err) => {
                    tracing::error!(room_id = %self.room_id, error = %err, "codec failure firing deadline");
                    return;
                }
            };
            state = next;
            outcome = match self.game.outcome(&state) {
                Ok(outcome) => outcome,
                Err(err) => {
                    tracing::error!(room_id = %self.room_id, error = %err, "codec failure evaluating outcome");
                    None
                }
            };
            let next_due = self.game.deadline(&state).ok().flatten();
            match next_due {
                Some(next_due) if next_due <= due => {
                    tracing::error!(
                        room_id = %self.room_id,
                        game_id = self.game.id(),
                        "game did not advance its deadline in on_deadline; ignoring it"
                    );
                    self.stalled_deadline = Some(next_due);
                    break;
                }
                Some(next_due) if outcome.is_none() && next_due <= now => due = next_due,
                _ => break,
            }
        }
        self.commit_state(state, outcome).await;
    }

    async fn handle_command(&mut self, command: RoomCommand) {
        match command {
            RoomCommand::Join { player_token, join } => {
                self.last_activity = Instant::now();
                match player_token {
                    Some(token) => self.reconnect_player(&token, join).await,
                    None => self.seat_new_player(join).await,
                }
            }
            RoomCommand::StartGame { player_id, conn_id } => {
                self.last_activity = Instant::now();
                if self.is_active_connection(&player_id, conn_id) {
                    self.handle_start_game(&player_id).await;
                }
            }
            RoomCommand::Action {
                player_id,
                conn_id,
                payload,
            } => {
                self.last_activity = Instant::now();
                if self.is_active_connection(&player_id, conn_id) {
                    self.handle_action(&player_id, payload).await;
                }
            }
            RoomCommand::Leave { player_id, conn_id } => {
                self.last_activity = Instant::now();
                if self.is_active_connection(&player_id, conn_id) {
                    self.handle_leave(&player_id).await;
                }
            }
            RoomCommand::Kick {
                player_id,
                conn_id,
                target,
            } => {
                self.last_activity = Instant::now();
                if self.is_active_connection(&player_id, conn_id) {
                    self.handle_kick(&player_id, &target).await;
                }
            }
            RoomCommand::Disconnect { player_id, conn_id } => {
                self.handle_disconnect(&player_id, conn_id);
            }
        }
    }

    async fn reconnect_player(&mut self, token: &str, join: JoinCommand) {
        let Some(seat_idx) = self
            .players
            .iter()
            .position(|seat| seat.player_token == token)
        else {
            let _ = join
                .reply
                .send(JoinResult::Rejected("Invalid player token".to_string()));
            return;
        };

        let new_name = match join.name.as_deref().map(validate_name).transpose() {
            Ok(name) => name,
            Err(reason) => {
                let _ = join.reply.send(JoinResult::Rejected(reason));
                return;
            }
        };

        let seat = &mut self.players[seat_idx];
        let player_id = seat.player_id.clone();
        let player_token = seat.player_token.clone();
        let renamed = match new_name {
            Some(name) if name != seat.name => {
                seat.name = name;
                true
            }
            _ => false,
        };
        if renamed && let Err(err) = self.persist().await {
            tracing::error!(room_id = %self.room_id, error = %err, "failed to persist rename");
        }

        // Replacing an older connection for the same seat drops its sender,
        // which makes that stale socket close itself.
        self.register_connection(&player_id, join.conn_id, join.sender);
        let _ = join.reply.send(JoinResult::Accepted {
            player_id: player_id.clone(),
            conn_id: join.conn_id,
        });

        let players = self.roster();
        self.send_to_player(
            &player_id,
            ServerMessage::Joined {
                player_id: player_id.clone(),
                player_token,
                game_id: self.game.id().to_string(),
                settings: self.settings.clone(),
                players: players.clone(),
            },
        );
        if renamed {
            self.broadcast(&ServerMessage::PlayersUpdate { players }, Some(&player_id));
        }

        match self.status {
            RoomStatus::Lobby => {}
            RoomStatus::Active => self.send_view_to(&player_id),
            RoomStatus::Finished => {
                self.send_view_to(&player_id);
                if let Some(outcome) = self.outcome.clone() {
                    self.send_to_player(&player_id, ServerMessage::MatchEnded { outcome });
                }
            }
        }
    }

    async fn seat_new_player(&mut self, join: JoinCommand) {
        if self.status != RoomStatus::Lobby {
            let _ = join
                .reply
                .send(JoinResult::Rejected("Game already started".to_string()));
            return;
        }

        if self.players.len() >= self.game.max_players() {
            let _ = join
                .reply
                .send(JoinResult::Rejected("Room is full".to_string()));
            return;
        }

        let seat_number = self.next_seat_number();
        let player_id = format!("p{seat_number}");
        let name = match join.name.as_deref().map(validate_name) {
            Some(Ok(name)) => name,
            Some(Err(reason)) => {
                let _ = join.reply.send(JoinResult::Rejected(reason));
                return;
            }
            None => format!("Player {seat_number}"),
        };
        let player_token = Uuid::new_v4().to_string();
        self.players.push(PlayerSeat {
            player_id: player_id.clone(),
            player_token: player_token.clone(),
            name,
            forfeited: false,
        });

        if let Err(err) = self.persist().await {
            tracing::error!(room_id = %self.room_id, error = %err, "failed to persist new seat");
            self.players.pop();
            let _ = join.reply.send(JoinResult::Rejected(
                "Failed to persist player seat".to_string(),
            ));
            return;
        }

        self.register_connection(&player_id, join.conn_id, join.sender);
        let _ = join.reply.send(JoinResult::Accepted {
            player_id: player_id.clone(),
            conn_id: join.conn_id,
        });

        let players = self.roster();
        self.send_to_player(
            &player_id,
            ServerMessage::Joined {
                player_id: player_id.clone(),
                player_token,
                game_id: self.game.id().to_string(),
                settings: self.settings.clone(),
                players: players.clone(),
            },
        );
        self.broadcast(&ServerMessage::PlayersUpdate { players }, Some(&player_id));

        if self.players.len() >= self.game.max_players() {
            self.start_match().await;
        }
    }

    /// Smallest `N` such that `pN` is not taken. Seats freed by leave/kick are
    /// reused, so IDs never collide.
    fn next_seat_number(&self) -> usize {
        let taken = |n: usize| {
            let id = format!("p{n}");
            self.players.iter().any(|seat| seat.player_id == id)
        };
        // Among `len + 1` candidates at least one is free (pigeonhole).
        (1..=self.players.len() + 1)
            .find(|&n| !taken(n))
            .unwrap_or(self.players.len() + 1)
    }

    async fn handle_start_game(&mut self, player_id: &str) {
        if self.status != RoomStatus::Lobby {
            self.send_error(player_id, "Game already started");
            return;
        }
        if self.host_id() != Some(player_id) {
            self.send_error(player_id, "Only the host can start the game");
            return;
        }
        if self.players.len() < self.game.min_players() {
            self.send_error(player_id, "Not enough players to start");
            return;
        }
        self.start_match().await;
    }

    async fn start_match(&mut self) {
        let player_ids = self.player_ids();
        let seed = Uuid::new_v4().as_u128() as u64;
        let state = match self.game.initial_state(
            &player_ids,
            &self.settings,
            seed,
            now_timestamp(),
        ) {
            Ok(state) => state,
            Err(err) => {
                tracing::error!(room_id = %self.room_id, error = %err, "failed to create initial state");
                self.broadcast_error("Failed to start game");
                return;
            }
        };

        let immediate_outcome = match self.game.outcome(&state) {
            Ok(outcome) => outcome,
            Err(err) => {
                tracing::error!(room_id = %self.room_id, error = %err, "failed to evaluate initial outcome");
                self.broadcast_error("Failed to start game");
                return;
            }
        };

        self.status = RoomStatus::Active;
        self.commit_state(state, immediate_outcome).await;
    }

    async fn handle_action(&mut self, player_id: &str, payload: Value) {
        // A move arriving just after a deadline is judged after the timeout.
        self.fire_due_deadlines().await;
        if self.status != RoomStatus::Active {
            self.reject_action(player_id, "Match is not active");
            return;
        }

        match self.seat(player_id) {
            None => {
                self.reject_action(player_id, "Player is not seated in this room");
                return;
            }
            Some(seat) if seat.forfeited => {
                self.reject_action(player_id, "You have forfeited this match");
                return;
            }
            Some(_) => {}
        }

        let Some(current_state) = &self.state_json else {
            self.send_error(player_id, "Missing active game state");
            return;
        };

        let next_state = match self.game.apply_action(
            current_state,
            player_id,
            payload,
            now_timestamp(),
        ) {
            Ok(ActionOutcome::Applied(updated)) => updated,
            Ok(ActionOutcome::Rejected(reason)) => {
                self.send_to_player(player_id, ServerMessage::ActionRejected { reason });
                return;
            }
            Err(err) => {
                tracing::error!(room_id = %self.room_id, error = %err, "codec failure applying action");
                self.send_error(player_id, "Internal game state error");
                return;
            }
        };

        let outcome = match self.game.outcome(&next_state) {
            Ok(outcome) => outcome,
            Err(err) => {
                tracing::error!(room_id = %self.room_id, error = %err, "codec failure evaluating outcome");
                self.send_error(player_id, "Internal game state error");
                return;
            }
        };

        self.commit_state(next_state, outcome).await;
    }

    async fn handle_leave(&mut self, player_id: &str) {
        // Release first so the leaver gets `Left` rather than the roster update.
        self.release_connection(player_id, ServerMessage::Left);
        match self.status {
            RoomStatus::Lobby => self.remove_seat(player_id).await,
            RoomStatus::Active => self.forfeit_player(player_id).await,
            RoomStatus::Finished => {}
        }
    }

    async fn handle_kick(&mut self, player_id: &str, target: &str) {
        if self.host_id() != Some(player_id) {
            self.send_error(player_id, "Only the host can kick players");
            return;
        }
        if target == player_id {
            self.send_error(player_id, "Use Leave to leave the room");
            return;
        }
        let Some(target_forfeited) = self.seat(target).map(|seat| seat.forfeited) else {
            self.send_error(player_id, "No such player");
            return;
        };

        match self.status {
            RoomStatus::Finished => self.send_error(player_id, "Match is over"),
            RoomStatus::Active if target_forfeited => {
                self.send_error(player_id, "Player already forfeited");
            }
            RoomStatus::Lobby => {
                self.release_connection(target, ServerMessage::Kicked);
                self.remove_seat(target).await;
            }
            RoomStatus::Active => {
                self.release_connection(target, ServerMessage::Kicked);
                self.forfeit_player(target).await;
            }
        }
    }

    /// Free a lobby seat entirely; its token stops working.
    async fn remove_seat(&mut self, player_id: &str) {
        self.players.retain(|seat| seat.player_id != player_id);
        if let Err(err) = self.persist().await {
            tracing::error!(room_id = %self.room_id, error = %err, "failed to persist seat removal");
        }
        let players = self.roster();
        self.broadcast(&ServerMessage::PlayersUpdate { players }, None);
    }

    /// Mark `player_id` as forfeited mid-match and end the match if at most one
    /// player remains. The forfeited seat keeps its token so the player can
    /// still reconnect to watch, but its actions are rejected.
    async fn forfeit_player(&mut self, player_id: &str) {
        self.fire_due_deadlines().await;
        if self.status != RoomStatus::Active {
            return;
        }
        let Some(seat) = self
            .players
            .iter_mut()
            .find(|seat| seat.player_id == player_id && !seat.forfeited)
        else {
            return;
        };
        seat.forfeited = true;

        let players = self.roster();
        self.broadcast(&ServerMessage::PlayersUpdate { players }, None);

        let Some(state) = self.state_json.clone() else {
            if let Err(err) = self.persist().await {
                tracing::error!(room_id = %self.room_id, error = %err, "failed to persist forfeit");
            }
            return;
        };
        let next_state = match self.game.forfeit(&state, player_id, now_timestamp()) {
            Ok(next) => next,
            Err(err) => {
                tracing::error!(room_id = %self.room_id, error = %err, "codec failure applying forfeit");
                state
            }
        };
        let game_outcome = match self.game.outcome(&next_state) {
            Ok(outcome) => outcome,
            Err(err) => {
                tracing::error!(room_id = %self.room_id, error = %err, "codec failure evaluating outcome");
                None
            }
        };
        let outcome = game_outcome.or_else(|| self.last_player_standing());
        self.commit_state(next_state, outcome).await;
    }

    /// Outcome forced by forfeits: the sole remaining player wins, and a match
    /// with nobody left is a draw.
    fn last_player_standing(&self) -> Option<GameOutcome> {
        let mut remaining = self.players.iter().filter(|seat| !seat.forfeited);
        match (remaining.next(), remaining.next()) {
            (None, _) => Some(GameOutcome::Draw),
            (Some(seat), None) => Some(GameOutcome::Winner(seat.player_id.clone())),
            (Some(_), Some(_)) => None,
        }
    }

    /// Store a new authoritative state, persist it, and broadcast views (plus
    /// `MatchEnded` when `outcome` is set).
    async fn commit_state(&mut self, state: Value, outcome: Option<GameOutcome>) {
        self.state_json = Some(state);
        if let Some(outcome) = &outcome {
            self.status = RoomStatus::Finished;
            self.outcome = Some(outcome.clone());
            self.finished_at = Some(Instant::now());
        }
        self.refresh_deadline();
        if let Err(err) = self.persist().await {
            tracing::error!(room_id = %self.room_id, error = %err, "failed to persist room state");
        }
        self.broadcast_views();
        if let Some(outcome) = outcome {
            self.broadcast(&ServerMessage::MatchEnded { outcome }, None);
        }
    }

    fn handle_disconnect(&mut self, player_id: &str, conn_id: Uuid) {
        if self.is_active_connection(player_id, conn_id) {
            self.connections.remove(player_id);
        }
        self.mark_empty_if_needed();
    }

    fn mark_empty_if_needed(&mut self) {
        if self.had_connection && self.connections.is_empty() && self.empty_since.is_none() {
            self.empty_since = Some(Instant::now());
        }
    }

    fn register_connection(
        &mut self,
        player_id: &str,
        conn_id: Uuid,
        tx: mpsc::Sender<ServerMessage>,
    ) {
        self.connections
            .insert(player_id.to_string(), ConnectedClient { conn_id, tx });
        self.had_connection = true;
        self.empty_since = None;
    }

    fn is_active_connection(&self, player_id: &str, conn_id: Uuid) -> bool {
        self.connections
            .get(player_id)
            .is_some_and(|client| client.conn_id == conn_id)
    }

    fn seat(&self, player_id: &str) -> Option<&PlayerSeat> {
        self.players.iter().find(|seat| seat.player_id == player_id)
    }

    /// The host is the first seat that has not forfeited.
    fn host_id(&self) -> Option<&str> {
        self.players
            .iter()
            .find(|seat| !seat.forfeited)
            .map(|seat| seat.player_id.as_str())
    }

    fn roster(&self) -> Vec<PlayerInfo> {
        self.players
            .iter()
            .map(|seat| PlayerInfo {
                player_id: seat.player_id.clone(),
                name: seat.name.clone(),
                forfeited: seat.forfeited,
            })
            .collect()
    }

    /// Send a final `farewell` and forget the player's connection; dropping
    /// the sender makes their WebSocket task close the socket.
    fn release_connection(&mut self, player_id: &str, farewell: ServerMessage) {
        if let Some(client) = self.connections.remove(player_id) {
            let _ = try_deliver(&client, farewell);
        }
        self.mark_empty_if_needed();
    }

    fn send_error(&mut self, player_id: &str, message: &str) {
        self.send_to_player(
            player_id,
            ServerMessage::Error {
                message: message.to_string(),
            },
        );
    }

    fn reject_action(&mut self, player_id: &str, reason: &str) {
        self.send_to_player(
            player_id,
            ServerMessage::ActionRejected {
                reason: reason.to_string(),
            },
        );
    }

    fn player_ids(&self) -> Vec<String> {
        self.players
            .iter()
            .map(|seat| seat.player_id.clone())
            .collect()
    }

    /// Release connections whose outbound buffer is full or closed.
    ///
    /// Dropping a `ConnectedClient` drops the room's only sender for that
    /// socket, so the WebSocket task sees its channel close and disconnects
    /// the client, which can then reconnect with its token.
    fn drop_connections(&mut self, player_ids: &[String]) {
        for player_id in player_ids {
            if self.connections.remove(player_id).is_some() {
                tracing::warn!(
                    room_id = %self.room_id,
                    player_id = %player_id,
                    "dropping slow or closed client connection"
                );
            }
        }
        self.mark_empty_if_needed();
    }

    fn send_to_player(&mut self, player_id: &str, msg: ServerMessage) {
        let delivered = self
            .connections
            .get(player_id)
            .is_none_or(|client| try_deliver(client, msg));
        if !delivered {
            self.drop_connections(&[player_id.to_string()]);
        }
    }

    fn view_for(&self, player_id: &str) -> Option<ServerMessage> {
        let state = self.state_json.as_ref()?;
        match self.game.player_view(state, player_id) {
            Ok(view) => Some(ServerMessage::StateUpdate {
                view,
                server_time: now_timestamp(),
            }),
            Err(err) => {
                tracing::error!(
                    room_id = %self.room_id,
                    player_id = %player_id,
                    error = %err,
                    "failed to project player view"
                );
                None
            }
        }
    }

    fn send_view_to(&mut self, player_id: &str) {
        if let Some(msg) = self.view_for(player_id) {
            self.send_to_player(player_id, msg);
        }
    }

    fn broadcast_views(&mut self) {
        let failed: Vec<String> = self
            .connections
            .iter()
            .filter(|(player_id, client)| {
                self.view_for(player_id)
                    .is_some_and(|msg| !try_deliver(client, msg))
            })
            .map(|(player_id, _)| player_id.clone())
            .collect();
        self.drop_connections(&failed);
    }

    /// Send `msg` to every connected player except `excluded`.
    fn broadcast(&mut self, msg: &ServerMessage, excluded: Option<&str>) {
        let failed: Vec<String> = self
            .connections
            .iter()
            .filter(|(player_id, _)| excluded != Some(player_id.as_str()))
            .filter(|(_, client)| !try_deliver(client, msg.clone()))
            .map(|(player_id, _)| player_id.clone())
            .collect();
        self.drop_connections(&failed);
    }

    fn broadcast_error(&mut self, message: &str) {
        let msg = ServerMessage::Error {
            message: message.to_string(),
        };
        self.broadcast(&msg, None);
    }

    async fn persist(&self) -> Result<(), crate::error::StorageError> {
        let snapshot = RoomSnapshot {
            room_id: self.room_id.clone(),
            game_id: self.game.id().to_string(),
            settings: self.settings.clone(),
            status: self.status,
            state_json: self.state_json.clone(),
            outcome: self.outcome.clone(),
            players: self.players.clone(),
            updated_at: now_unix_secs(),
        };
        self.storage.save_room_snapshot(&snapshot).await
    }

    async fn evict(&self) {
        if let Err(err) = self.persist().await {
            tracing::error!(room_id = %self.room_id, error = %err, "failed to flush room before eviction");
        }
        self.rooms
            .remove_if(&self.room_id, |_, handle| handle.actor_id == self.actor_id);
        tracing::info!(room_id = %self.room_id, "evicted room actor from memory");
    }
}

/// Trim and validate a display name, returning a client-facing reason on failure.
fn validate_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    let len = name.chars().count();
    if len == 0 || len > MAX_NAME_CHARS {
        return Err(format!("Name must be 1-{MAX_NAME_CHARS} characters"));
    }
    if name.chars().any(char::is_control) {
        return Err("Name must not contain control characters".to_string());
    }
    Ok(name.to_string())
}

/// Queue `msg` for `client` without waiting.
///
/// The room actor must never block on a single client: a stalled socket would
/// otherwise freeze the room for every player. Returns `false` when the client's
/// buffer is full or its socket is gone, signalling that it should be dropped.
fn try_deliver(client: &ConnectedClient, msg: ServerMessage) -> bool {
    client.tx.try_send(msg).is_ok()
}

fn generate_room_code() -> String {
    let bytes = Uuid::new_v4().into_bytes();
    let mut code = String::with_capacity(ROOM_CODE_LEN);
    for byte in bytes.iter().take(ROOM_CODE_LEN) {
        let idx = usize::from(*byte) % ROOM_CODE_ALPHABET.len();
        code.push(char::from(ROOM_CODE_ALPHABET[idx]));
    }
    code
}

fn now_timestamp() -> Timestamp {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    Timestamp::from_millis(u64::try_from(millis).unwrap_or(u64::MAX))
}

/// The monotonic `Instant` corresponding to wall-clock `deadline` (now if past).
fn instant_for(deadline: Timestamp) -> Instant {
    Instant::now() + deadline.saturating_duration_since(now_timestamp())
}

/// Sleep until `deadline`, or forever when there is none.
async fn sleep_until_opt(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

fn now_unix_secs() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    i64::try_from(secs).unwrap_or(i64::MAX)
}
