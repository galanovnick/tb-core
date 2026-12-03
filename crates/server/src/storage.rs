//! SQLite persistence layer using WAL mode for room snapshots and player seats.

use std::str::FromStr;

use serde_json::Value;
use sqlx::{
    Row,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions},
};
use turn_core::GameOutcome;

use crate::error::StorageError;

/// Lifecycle phase of a game room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomStatus {
    /// Waiting for players to join and the host (or capacity) to start.
    Lobby,
    /// Match is in progress and accepting validated player actions.
    Active,
    /// Match has ended; actions are rejected and memory eviction is scheduled.
    Finished,
}

impl RoomStatus {
    /// Return the canonical database string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lobby => "lobby",
            Self::Active => "active",
            Self::Finished => "finished",
        }
    }

    /// Parse a stored database status string into [`RoomStatus`].
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidStatus`] if `raw` is not one of
    /// `"lobby"`, `"active"`, or `"finished"`.
    pub fn parse(raw: &str) -> Result<Self, StorageError> {
        match raw {
            "lobby" => Ok(Self::Lobby),
            "active" => Ok(Self::Active),
            "finished" => Ok(Self::Finished),
            other => Err(StorageError::InvalidStatus(other.to_string())),
        }
    }
}

/// Persisted seat assignment binding a `player_id` to its secret reconnect token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerSeat {
    /// Public player identifier inside the room (e.g. `"p1"`).
    pub player_id: String,
    /// Secret UUID v4 token used for reconnection.
    pub player_token: String,
    /// Display name shown to other players.
    pub name: String,
    /// `true` once the player left or was kicked during an active match.
    pub forfeited: bool,
}

/// Complete persisted room snapshot used to reload an evicted room from SQLite.
#[derive(Debug, Clone, PartialEq)]
pub struct RoomSnapshot {
    /// Unique room identifier.
    pub room_id: String,
    /// Registered game identifier.
    pub game_id: String,
    /// Canonical serialized `Game::Settings` chosen at creation (`null` for
    /// rooms created before settings existed, meaning defaults).
    pub settings: Value,
    /// Current lifecycle phase.
    pub status: RoomStatus,
    /// Serialized `Game::State` once the match has started.
    pub state_json: Option<Value>,
    /// Serialized [`GameOutcome`] once the match has finished.
    pub outcome: Option<GameOutcome>,
    /// Ordered list of seated players.
    pub players: Vec<PlayerSeat>,
    /// Unix epoch timestamp (seconds) of the last update.
    pub updated_at: i64,
}

/// Async SQLite storage handle backed by a connection pool in WAL mode.
#[derive(Clone)]
pub struct Storage {
    pool: SqlitePool,
}

impl Storage {
    /// Open (or create) the SQLite database at `database_url`, enable WAL mode and
    /// foreign keys, and apply schema migrations.
    ///
    /// # Errors
    /// Returns [`StorageError`] if connecting, setting pragmas, or migrating fails.
    ///
    /// # Examples
    /// ```
    /// # async fn example() -> Result<(), turn_server::error::StorageError> {
    /// use turn_server::storage::Storage;
    ///
    /// let storage = Storage::connect("sqlite::memory:").await?;
    /// assert!(!storage.room_exists("MISSING").await?);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn connect(database_url: &str) -> Result<Self, StorageError> {
        let options = SqliteConnectOptions::from_str(database_url)?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .foreign_keys(true);

        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(options)
            .await?;

        let storage = Self { pool };
        storage.migrate().await?;
        Ok(storage)
    }

    /// Create the `rooms` and `room_players` tables if they do not already exist.
    ///
    /// # Errors
    /// Returns [`StorageError::Database`] if executing DDL statements fails.
    pub async fn migrate(&self) -> Result<(), StorageError> {
        sqlx::query(
            r"
            CREATE TABLE IF NOT EXISTS rooms (
                id TEXT PRIMARY KEY,
                game_id TEXT NOT NULL,
                status TEXT NOT NULL,
                settings_json TEXT,
                state_json TEXT,
                outcome_json TEXT,
                updated_at INTEGER NOT NULL
            )
            ",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            r"
            CREATE TABLE IF NOT EXISTS room_players (
                room_id TEXT NOT NULL,
                player_id TEXT NOT NULL,
                player_token TEXT NOT NULL,
                seat_index INTEGER NOT NULL DEFAULT 0,
                name TEXT NOT NULL DEFAULT '',
                forfeited INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (room_id, player_id),
                FOREIGN KEY (room_id) REFERENCES rooms(id) ON DELETE CASCADE
            )
            ",
        )
        .execute(&self.pool)
        .await?;

        // Databases created by older versions lack these columns;
        // `CREATE TABLE IF NOT EXISTS` leaves existing tables untouched.
        self.add_missing_columns(
            "rooms",
            &[(
                "settings_json",
                "ALTER TABLE rooms ADD COLUMN settings_json TEXT",
            )],
        )
        .await?;
        self.add_missing_columns(
            "room_players",
            &[
                (
                    "name",
                    "ALTER TABLE room_players ADD COLUMN name TEXT NOT NULL DEFAULT ''",
                ),
                (
                    "forfeited",
                    "ALTER TABLE room_players ADD COLUMN forfeited INTEGER NOT NULL DEFAULT 0",
                ),
            ],
        )
        .await?;

        Ok(())
    }

    /// Run each `ALTER TABLE` in `columns` whose column is missing from `table`.
    async fn add_missing_columns(
        &self,
        table: &str,
        columns: &[(&str, &str)],
    ) -> Result<(), StorageError> {
        let existing: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info(?1)")
            .bind(table)
            .fetch_all(&self.pool)
            .await?;
        for (column, ddl) in columns {
            if !existing.iter().any(|name| name == column) {
                sqlx::query(ddl).execute(&self.pool).await?;
            }
        }
        Ok(())
    }

    /// Query the active SQLite journal mode (for diagnostics and tests).
    ///
    /// # Errors
    /// Returns [`StorageError::Database`] if the pragma query fails.
    pub async fn journal_mode(&self) -> Result<String, StorageError> {
        let mode: String = sqlx::query_scalar("PRAGMA journal_mode;")
            .fetch_one(&self.pool)
            .await?;
        Ok(mode)
    }

    /// Check whether a room with `room_id` exists in SQLite.
    ///
    /// # Errors
    /// Returns [`StorageError::Database`] if the query fails.
    pub async fn room_exists(&self, room_id: &str) -> Result<bool, StorageError> {
        let exists: Option<i64> = sqlx::query_scalar("SELECT 1 FROM rooms WHERE id = ?1 LIMIT 1")
            .bind(room_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(exists.is_some())
    }

    /// Insert a newly created room in the `lobby` state with its canonical `settings`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if serializing settings or the insert fails
    /// (for instance on a duplicate ID).
    pub async fn create_room(
        &self,
        room_id: &str,
        game_id: &str,
        settings: &Value,
        updated_at: i64,
    ) -> Result<(), StorageError> {
        sqlx::query(
            r"
            INSERT INTO rooms (id, game_id, status, settings_json, state_json, outcome_json, updated_at)
            VALUES (?1, ?2, ?3, ?4, NULL, NULL, ?5)
            ",
        )
        .bind(room_id)
        .bind(game_id)
        .bind(RoomStatus::Lobby.as_str())
        .bind(serde_json::to_string(settings)?)
        .bind(updated_at)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Atomically persist the full [`RoomSnapshot`] (`rooms` row and `room_players` seats).
    ///
    /// # Errors
    /// Returns [`StorageError`] if JSON serialization or the SQLite transaction fails.
    pub async fn save_room_snapshot(&self, snapshot: &RoomSnapshot) -> Result<(), StorageError> {
        // Settings never change after creation; they are only written when a
        // snapshot inserts a brand-new row.
        let settings_text = (!snapshot.settings.is_null())
            .then(|| serde_json::to_string(&snapshot.settings))
            .transpose()?;
        let state_text = snapshot
            .state_json
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let outcome_text = snapshot
            .outcome
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;

        let mut tx = self.pool.begin().await?;

        sqlx::query(
            r"
            INSERT INTO rooms
                (id, game_id, status, settings_json, state_json, outcome_json, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
            ON CONFLICT(id) DO UPDATE SET
                status = excluded.status,
                state_json = excluded.state_json,
                outcome_json = excluded.outcome_json,
                updated_at = excluded.updated_at
            ",
        )
        .bind(&snapshot.room_id)
        .bind(&snapshot.game_id)
        .bind(snapshot.status.as_str())
        .bind(&settings_text)
        .bind(&state_text)
        .bind(&outcome_text)
        .bind(snapshot.updated_at)
        .execute(&mut *tx)
        .await?;

        // Rewrite the roster so seats freed by leave/kick disappear (and their
        // tokens stop working). Rooms hold a handful of seats, so this is cheap.
        sqlx::query("DELETE FROM room_players WHERE room_id = ?1")
            .bind(&snapshot.room_id)
            .execute(&mut *tx)
            .await?;

        for (index, seat) in snapshot.players.iter().enumerate() {
            let seat_index = i64::try_from(index).unwrap_or(i64::MAX);
            sqlx::query(
                r"
                INSERT INTO room_players
                    (room_id, player_id, player_token, seat_index, name, forfeited)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                ",
            )
            .bind(&snapshot.room_id)
            .bind(&seat.player_id)
            .bind(&seat.player_token)
            .bind(seat_index)
            .bind(&seat.name)
            .bind(seat.forfeited)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok(())
    }

    /// Load a room and its ordered player seats from SQLite.
    ///
    /// Returns `Ok(None)` when no room exists with `room_id`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the database query or stored JSON parsing fails.
    pub async fn load_room(&self, room_id: &str) -> Result<Option<RoomSnapshot>, StorageError> {
        let row = sqlx::query(
            r"
            SELECT id, game_id, status, settings_json, state_json, outcome_json, updated_at
            FROM rooms
            WHERE id = ?1
            ",
        )
        .bind(room_id)
        .fetch_optional(&self.pool)
        .await?;

        let Some(row) = row else {
            return Ok(None);
        };

        let status_raw: String = row.try_get("status")?;
        let status = RoomStatus::parse(&status_raw)?;

        let settings_raw: Option<String> = row.try_get("settings_json")?;
        let settings = match settings_raw.as_deref() {
            Some(raw) => serde_json::from_str(raw)?,
            None => Value::Null,
        };

        let state_raw: Option<String> = row.try_get("state_json")?;
        let state_json = state_raw.as_deref().map(serde_json::from_str).transpose()?;

        let outcome_raw: Option<String> = row.try_get("outcome_json")?;
        let outcome = outcome_raw
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?;

        let player_rows = sqlx::query(
            r"
            SELECT player_id, player_token, name, forfeited
            FROM room_players
            WHERE room_id = ?1
            ORDER BY seat_index ASC, rowid ASC
            ",
        )
        .bind(room_id)
        .fetch_all(&self.pool)
        .await?;

        let mut players = Vec::with_capacity(player_rows.len());
        for p_row in player_rows {
            players.push(PlayerSeat {
                player_id: p_row.try_get("player_id")?,
                player_token: p_row.try_get("player_token")?,
                name: p_row.try_get("name")?,
                forfeited: p_row.try_get("forfeited")?,
            });
        }

        Ok(Some(RoomSnapshot {
            room_id: row.try_get("id")?,
            game_id: row.try_get("game_id")?,
            settings,
            status,
            state_json,
            outcome,
            players,
            updated_at: row.try_get("updated_at")?,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn migrate_adds_missing_columns_to_old_databases() {
        let dir = tempfile::TempDir::new().unwrap();
        let url = format!("sqlite://{}", dir.path().join("old.db").display());

        // Schema as created before names and forfeits existed.
        {
            let options = SqliteConnectOptions::from_str(&url)
                .unwrap()
                .create_if_missing(true);
            let pool = SqlitePoolOptions::new()
                .connect_with(options)
                .await
                .unwrap();
            for ddl in [
                "CREATE TABLE rooms (id TEXT PRIMARY KEY, game_id TEXT NOT NULL, status TEXT NOT NULL, state_json TEXT, outcome_json TEXT, updated_at INTEGER NOT NULL)",
                "CREATE TABLE room_players (room_id TEXT NOT NULL, player_id TEXT NOT NULL, player_token TEXT NOT NULL, seat_index INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (room_id, player_id))",
                "INSERT INTO rooms VALUES ('OLD', 'g', 'lobby', NULL, NULL, 0)",
                "INSERT INTO room_players VALUES ('OLD', 'p1', 't1', 0)",
            ] {
                sqlx::query(ddl).execute(&pool).await.unwrap();
            }
            pool.close().await;
        }

        let storage = Storage::connect(&url).await.unwrap();
        let mut snapshot = storage.load_room("OLD").await.unwrap().unwrap();
        assert_eq!(snapshot.settings, Value::Null);
        assert_eq!(snapshot.players[0].name, "");
        assert!(!snapshot.players[0].forfeited);

        // Seats removed from the snapshot are deleted on save.
        snapshot.players = vec![PlayerSeat {
            player_id: "p2".into(),
            player_token: "t2".into(),
            name: "Ada".into(),
            forfeited: true,
        }];
        storage.save_room_snapshot(&snapshot).await.unwrap();
        let reloaded = storage.load_room("OLD").await.unwrap().unwrap();
        assert_eq!(reloaded.players, snapshot.players);
    }
}
