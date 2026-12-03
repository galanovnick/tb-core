# Turn-Based Game Core — Architecture (Phase 1)

## 1. Overview & Goals

This document defines the **Phase 1** architecture for a reusable, low-resource, game-agnostic backend core for turn-based web games.

* **Deployment Model:** Single Tiny VPS / Container (e.g., 1 vCPU, 512MB–1GB RAM).
* **Scope (Phase 1):** Build the generic room engine, WebSocket transport, persistence layer, and `Game` trait contract, validated with a mock game in unit tests.
* **Extensibility proof:** `games/tictactoe` (rules plus web UI) and its deployment in `apps/server` were added without changing anything under `crates/` or `web/turn-client/`.
* **Design Principle:** The server knows how to manage rooms, seats, reconnections, and turns. It knows *nothing* about specific game rules.

---

## 2. Tech Stack

| Layer | Technology | Why |
| :--- | :--- | :--- |
| **Language** | Rust | Tiny memory footprint, no GC pauses, single static binary. |
| **HTTP / WebSocket** | `axum` + `tokio` | Holds thousands of idle WebSocket connections in a few MB of RAM. |
| **Serialization** | `serde` + `serde_json` | Standard JSON wire protocol for web clients. |
| **Persistence** | SQLite (`sqlx`) | Zero separate DB server; embedded file on disk with WAL mode enabled. |
| **Type Sharing** | `ts-rs` (optional) | Auto-generates TypeScript definitions from Rust structs for web clients. |

---

## 3. Workspace Structure

```text
turn-core/
├── Cargo.toml                 # Workspace manifest: members = crates/*, games/*, apps/*
├── crates/                    # The engine. Games never require changes here.
│   ├── core/                  # Pure traits & protocol types (no I/O)
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── game.rs        # Game trait, GameOutcome, Standing
│   │       ├── time.rs        # Timestamp (Unix milliseconds) for timers
│   │       └── protocol.rs    # Client/Server WebSocket message enums
│   └── server/                # Library: Axum + Tokio runtime, rooms, SQLite
│       ├── src/
│       │   ├── lib.rs         # Module exports + integration tests (MockGame)
│       │   ├── server.rs      # ServerConfig (env), run(): startup + graceful shutdown
│       │   ├── error.rs       # thiserror error types and HTTP error responses
│       │   ├── registry.rs    # DynGame type erasure + game factory registry
│       │   ├── room.rs        # Room actor / state machine, timers, RoomManager, eviction
│       │   ├── storage.rs     # SQLite persistence layer
│       │   └── ws.rs          # Axum router, HTTP endpoints, static files, WebSocket sessions
│       └── examples/
│           └── dev_server.rs  # Dev server with a tiny demo game (`race21`)
├── games/                     # One crate per game: rules (+ optional web/ UI)
│   └── tictactoe/             # turn-game-tictactoe, with web/ (index.html, app.js, style.css)
├── apps/
│   └── server/                # game-server binary: registers games, mounts their UIs, calls run()
└── web/
    └── turn-client/           # Dependency-free browser client (ES module, no build step)
```

### Adding a Game
1. Create `games/<name>/` with a library crate (depend on `turn-core` and `serde`) that implements `Game`. Unit-test the rules there.
2. Optionally add `games/<name>/web/`: static files that `import ... from '/client/turn-client.js'`.
3. In `apps/server`: add the crate to `Cargo.toml`, call `registry.register::<NewGame>()`, and mount the UI with `.with_static("/<name>", web_root.join("games/<name>/web"))`.

`cargo run -p game-server` then serves the API, `/client/turn-client.js`, and every game's UI from one origin. `WEB_ROOT` (default: the source checkout) locates the web files in a deployment.

---

## 4. The Game Contract (`crates/core`)

Every future game implements the `Game` trait. Because it is pure Rust with no networking or I/O, rules can be unit-tested in milliseconds.

```rust
use serde::{de::DeserializeOwned, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", content = "data")]
pub enum GameOutcome {
    Winner(String),          // Single winner (player_id)
    Winners(Vec<String>),    // Team win or tied 1st place
    Draw,                    // No winner (e.g., stalemate, full board)
    Ranked(Vec<Standing>),   // Full placement, e.g. scores or race finish order
}

pub struct Standing {
    pub player_id: String,
    pub rank: u32,           // 1 is best; tied players share a rank
    pub score: Option<i64>,  // Omitted from JSON when None
}

pub trait Game: Send + Sync + 'static {
    /// Per-room options chosen at creation (`()` if the game has none).
    type Settings: Serialize + DeserializeOwned + Default + Send + Sync;
    type State: Serialize + DeserializeOwned + Send + Sync;
    type Action: DeserializeOwned + Send;
    type View: Serialize;

    fn id() -> &'static str;
    fn min_players() -> usize;
    fn max_players() -> usize;

    /// Reject settings that deserialize but are out of range. Default: accept.
    fn validate_settings(_settings: &Self::Settings) -> Result<(), String> { Ok(()) }

    /// Build the initial authoritative state for the seated players.
    fn initial_state(players: &[String], settings: &Self::Settings, seed: u64, now: Timestamp) -> Self::State;

    /// Return Ok(()) if the action is legal, or Err(reason) if invalid.
    fn validate(state: &Self::State, player_id: &str, action: &Self::Action) -> Result<(), String>;

    /// Mutate the authoritative state with a validated action.
    fn apply(state: &mut Self::State, player_id: &str, action: Self::Action, now: Timestamp);

    /// Filter hidden information (cards, fog of war) for a specific player.
    fn player_view(state: &Self::State, player_id: &str) -> Self::View;

    /// Return Some(GameOutcome) if the match has ended, or None if still active.
    fn outcome(state: &Self::State) -> Option<GameOutcome>;

    /// Update state after `player_id` forfeits (leaves or is kicked) mid-match.
    /// Default: no-op. Games with 3+ players should override it to skip the
    /// forfeited player's turns.
    fn forfeit(_state: &mut Self::State, _player_id: &str, _now: Timestamp) {}

    /// When the server should call `on_deadline` next (turn timer, phase end).
    fn deadline(_state: &Self::State) -> Option<Timestamp> { None }

    /// The deadline `due` has passed: time out a turn, advance a phase, ...
    fn on_deadline(_state: &mut Self::State, _due: Timestamp) {}
}
```

The server never reads the clock on a game's behalf beyond passing `now`; `Game` stays a pure function of its inputs, so timer logic is unit-testable with made-up timestamps.

### Settings
* `POST /rooms` takes optional `settings`. Missing fields take their defaults (games should use `#[serde(default)]`); the server deserializes them into `Settings`, runs `validate_settings`, and rejects bad input with `400`.
* The normalized settings are stored with the room, returned from `POST /rooms`, sent to every player in `Joined`, and passed to `initial_state`. They cannot change after creation.
* `GET /games` lists each game's `default_settings` so generic clients can show them.

### Timers (Deadlines)
* After starting a match, and after every action, forfeit or deadline, the room asks `deadline(state)`. A room actor sleeps until the earliest deadline, then calls `on_deadline(state, due)`, persists, and broadcasts views as after an action.
* Before handling an action or forfeit, the room first fires any deadline that is already due, so a move arriving a moment late cannot beat the clock.
* Deadlines are wall-clock `Timestamp`s, so they survive restarts: a room reloaded from SQLite fires overdue deadlines one by one (each with its own `due`) before anything else, up to 10,000 in a row.
* If `on_deadline` leaves `deadline()` unchanged, the room ignores that deadline until the state changes, instead of spinning.
* A timed match with connected players is never idle-evicted; with everyone gone it is evicted as usual and catches up on reload.
* `StateUpdate` carries `server_time`, so clients can count down to deadlines in their view despite clock skew.

### Type-Erased Wrapper (`BoxedGame`)
Because `Game` has associated types (`State`, `Action`, `View`), it is not object-safe. `crates/server` wraps any `G: Game` in `BoxedGame<G>`, which implements the object-safe `DynGame` trait over `serde_json::Value`, allowing a single `Room` implementation to host any registered game. A malformed action payload becomes an `ActionRejected` reply rather than an error.

---

## 5. Core Engine Architecture (`crates/server`)

### Room Lifecycle
Each active match runs as an isolated **Room Actor** (a lightweight Tokio task owning its state, communicating via an `mpsc` channel).

0. **Create:** `POST /rooms` with `{ "game_id": "...", "settings": {...} }` validates the settings, persists a lobby room and returns a 6-character room code.
1. **Lobby:** Players join via room code. Room holds seats until `min_players` is met and the host sends `StartGame`, or starts automatically when the room reaches `max_players`. Connected players receive `PlayersUpdate` whenever the roster changes.
2. **Active:** Room calls `initial_state()`, persists the snapshot, and broadcasts each player's filtered `player_view()`. From here on the room also runs the game's deadlines (see Timers).
3. **Action Loop:**
   * Client sends `Action(serde_json::Value)` over WebSocket.
   * Room validates the sender owns a seat that has not forfeited, then runs `validate()` -> `apply()`.
   * Room persists the updated state to SQLite.
   * Room broadcasts the new `player_view()` individually to each connected player.
   * Room checks `outcome()`. If `Some(outcome)`, transitions to **Finished**.
4. **Finished:** Room broadcasts `MatchEnded { outcome }`, stops accepting actions, and schedules memory eviction after a short grace period.

### Host, Leave, Kick & Forfeit
* The **host** is the first seat in join order that has not forfeited. Only the host can `StartGame` and `Kick`. When the host leaves the lobby, the next seat becomes host.
* `Leave` and `Kick` act by phase:

| Phase | `Leave` (any player) | `Kick { player_id }` (host only, not self) |
| :--- | :--- | :--- |
| Lobby | Seat is freed; its token stops working | Seat is freed; its token stops working |
| Active | Player forfeits | Target forfeits |
| Finished | Connection closes; nothing changes | Rejected (`"Match is over"`) |

* The leaving player receives `Left` and the kicked player receives `Kicked`; the server then closes that socket. Everyone else gets `PlayersUpdate`.
* **Forfeit:** the seat is marked `forfeited`, `Game::forfeit` runs, and the room checks `outcome()`. If the game reports no outcome and one non-forfeited player remains, that player wins (`Winner`); if none remain, the match is a `Draw`. Otherwise the match continues and everyone gets new views.
* A forfeited seat keeps its token: the player can reconnect to watch, but their actions get `ActionRejected` (`"You have forfeited this match"`).
* Freed seat IDs are reused (the smallest free `pN`), so IDs never collide. There is no ban list: a kicked lobby player can join again as a new seat.

### Backpressure
* Each WebSocket connection has a bounded (64-message) channel from its room. The room actor only ever uses non-blocking `try_send`: a client whose buffer is full is dropped from the room so one stalled socket can never freeze a match for the other players.
* A connection's own direct replies (`Pong`, errors) are written straight to the socket, not queued.
* When a room releases a connection for any other reason (eviction, a newer connection for the same seat, or a client too slow to keep up), the server sends `Error` (`"Disconnected from room; reconnect with your player_token"`) and closes the socket. Clients should reconnect and `Join` with their `player_token`.

### Identity & Reconnection
* No user accounts required in Phase 1.
* On first join, the server assigns a `player_id` (`p1`, `p2`, ...) and a secret random `player_token` (UUID v4) and returns them to the client (stored in `localStorage`).
* **Display names:** `Join` takes an optional `name`. Names are trimmed and must be 1-24 characters with no control characters; otherwise the join is rejected. A new seat with no name is called `"Player N"`. Reconnecting with a different `name` renames the seat. Names need not be unique; `player_id` is the stable identifier. Names are display-only and are not passed to `Game`.
* If a player refreshes or drops connection, they reconnect with `player_token` to reclaim their seat and immediately receive their latest `player_view()` (plus `MatchEnded` if the match is over). A newer connection for the same seat replaces the older one, which is closed.

### Memory Management (Idle Eviction)
* Active rooms live in a `DashMap<RoomId, RoomHandle>`.
* If all players disconnect (or a room is idle for `N` minutes), the Room Actor flushes its latest state to SQLite and exits, freeing RAM. Any sockets still attached are closed with the reconnect `Error` described above.
* Timers are configured via env vars: `ROOM_IDLE_TIMEOUT_SECS` (default 300), `ROOM_EMPTY_EVICTION_SECS` (30), `ROOM_FINISHED_EVICTION_SECS` (30).
* Idle eviction is skipped while a game deadline is pending and someone is connected, because that match is still progressing without player input.
* When a player reconnects to an evicted `room_id`, the server reloads the state from SQLite and spawns a fresh Room Actor transparently. A short-lived per-room lock prevents duplicate actors during concurrent reloads; it is removed once the load finishes.

---

## 6. Wire Protocol

### HTTP Endpoints
| Method & Path | Body | Response |
| :--- | :--- | :--- |
| `GET /health` | - | `200 { "status": "ok" }` |
| `GET /games` | - | `200 { "games": [{ "id", "min_players", "max_players", "default_settings" }] }` |
| `POST /rooms` | `{ "game_id": "...", "settings": {...} }` (`settings` optional) | `201 { "room_id", "game_id", "settings" }`, or `400 { "error" }` for an unknown game or invalid settings |
| `GET /ws` | - | WebSocket upgrade (JSON messages below) |

A deployment can also mount static files and directories (`ServerConfig::with_static`). A directory mounted at `/game` redirects `/game` to `/game/` and serves `index.html` there.

`turn_server::server::ServerConfig::from_env()` reads the settings (the `apps/server` binary also loads a `.env` file if present): `BIND_ADDR` (default `0.0.0.0:3000`), `DATABASE_URL` (default `sqlite://turn_core.db`), `CORS_ALLOWED_ORIGINS`, the `ROOM_*` timers, and `RUST_LOG`.

### CORS & Origins
* `CORS_ALLOWED_ORIGINS` is a comma-separated list of exact origins (for example `https://game.example.com,http://localhost:5173`). Unset, empty, or `*` allows any origin.
* The HTTP API answers CORS preflights for `GET`/`POST` with `Content-Type`.
* Browsers do not apply CORS to WebSockets, so `/ws` checks the `Origin` header itself and returns `403` for origins not on the list. Requests without `Origin` (non-browser clients) are allowed.
* Allowing any origin is safe by default because nothing relies on cookies: seats are claimed with tokens sent in message bodies.

### WebSocket Messages

### Client -> Server
```json
{ "type": "Join", "room_id": "ABCD", "player_token": null, "name": "Ada" }
{ "type": "StartGame" }
{ "type": "Action", "payload": { ... } }
{ "type": "Leave" }
{ "type": "Kick", "player_id": "p2" }
{ "type": "Ping" }
```

### Server -> Client
```json
{ "type": "Joined", "player_id": "p1", "player_token": "uuid-...", "game_id": "tictactoe", "settings": { ... }, "players": [<PlayerInfo>, ...] }
{ "type": "PlayersUpdate", "players": [<PlayerInfo>, ...] }
{ "type": "StateUpdate", "view": { ... }, "server_time": 1767225600000 }
{ "type": "ActionRejected", "reason": "Not your turn" }
{ "type": "MatchEnded", "outcome": { "type": "Draw" } }
{ "type": "Error", "message": "Room not found" }
{ "type": "Pong" }
{ "type": "Left" }
{ "type": "Kicked" }
```

`PlayerInfo` is `{ "player_id": "p1", "name": "Ada", "forfeited": false }`. Rosters are in join order, so the first non-forfeited entry is the host.

`GameOutcome` uses an adjacent tag: `{ "type": "Winner", "data": "p1" }`, `{ "type": "Winners", "data": ["p1", "p2"] }`, `{ "type": "Draw" }`, `{ "type": "Ranked", "data": [{ "player_id": "p2", "rank": 1, "score": 40 }, ...] }`.

`server_time` and timestamps inside game views are Unix milliseconds.

---

## 7. Persistence (SQLite)

Run SQLite in **WAL mode** (`PRAGMA journal_mode=WAL;`) for fast concurrent reads/writes, with foreign keys enabled. Each room snapshot (room row plus its full seat list) is written in a single transaction, so seats freed by leave/kick are deleted. On startup, `migrate()` adds the `settings_json`, `name` and `forfeited` columns to databases created before they existed.

```sql
CREATE TABLE rooms (
    id TEXT PRIMARY KEY,
    game_id TEXT NOT NULL,
    status TEXT NOT NULL,          -- 'lobby' | 'active' | 'finished'
    settings_json TEXT,            -- Validated Game::Settings, fixed at creation
    state_json TEXT,               -- Serialized Game::State
    outcome_json TEXT,             -- Serialized GameOutcome (when finished)
    updated_at INTEGER NOT NULL
);

CREATE TABLE room_players (
    room_id TEXT NOT NULL,
    player_id TEXT NOT NULL,
    player_token TEXT NOT NULL,
    seat_index INTEGER NOT NULL DEFAULT 0,   -- Preserves join order on reload
    name TEXT NOT NULL DEFAULT '',           -- Display name
    forfeited INTEGER NOT NULL DEFAULT 0,    -- 1 once the player forfeited mid-match
    PRIMARY KEY (room_id, player_id),
    FOREIGN KEY (room_id) REFERENCES rooms(id) ON DELETE CASCADE
);
```

---

## 8. Web Client Core (`web/turn-client`)

`turn-client.js` is a single dependency-free ES module that browsers import directly (`<script type="module">`), with no bundler or build step. It is game-agnostic: games supply rendering and action payloads; the module supplies everything protocol-related.

* `TurnApi` wraps `GET /games` and `POST /rooms` (with optional settings).
* `TurnClient` (an `EventTarget`) joins a room with a display name and stores the seat token (in `localStorage` by default). It reconnects with exponential backoff and jitter, sends `Ping` heartbeats and replaces silent sockets, and tracks the game ID, settings, latest roster, view and outcome. `serverNow()` estimates the server clock from `server_time`, for countdowns.
* It emits `status`, `joined`, `players`, `state`, `rejected`, `ended`, `error`, `closed` and raw `message` events. `Left`, `Kicked` and a refused join stop it for good and do not trigger a reconnect.
* `playground.html` is a generic test bench (Pico CSS from a CDN, light/dark toggle). Use it with `cargo run -p turn-server --example dev_server`.

See [web/turn-client/README.md](web/turn-client/README.md) for the API. Tooling uses Node 22+ and a single dev dependency (TypeScript, for JSDoc type-checking only). `npm run check` runs the type check, unit tests (fake WebSocket), and end-to-end tests against a freshly started `dev_server`.

---

## 9. Phase 1 Deliverables

- [x] Initialize Cargo workspace (`crates/core`, `crates/server`).
- [x] Implement `Game` trait, `GameOutcome` enum, and `protocol.rs` in `crates/core`.
- [x] Implement `DynGame` type-erasure wrapper and `GameRegistry` in `crates/server`.
- [x] Implement `Room` Tokio actor with lobby, active, and finished states.
- [x] Implement Axum WebSocket upgrade handler and token-based reconnection.
- [x] Implement SQLite WAL storage for room snapshots and idle eviction/reload.
- [x] Add a `MockGame` strictly inside `#[cfg(test)]` to integration-test the full lifecycle (join, play, invalid move, reconnect, win/draw).
- [x] Display names, `Leave`/forfeit, host `Kick`, and CORS / WebSocket origin checks.
- [x] Dependency-free web client core (`web/turn-client`) with a playground and `dev_server` example.
- [x] Per-room settings, `Ranked` outcomes, and game deadlines (turn timers).
- [x] Library `run()` plus a deployment binary (`apps/server`) that serves game UIs as static files.
- [x] First game, `games/tictactoe` (optional turn timer, web UI), added without changing the engine.
