//! JSON WebSocket wire protocol messages exchanged between clients and the server.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{game::GameOutcome, time::Timestamp};

/// Public description of one seat in a room, as shown to every player.
///
/// The first non-forfeited entry of a roster is the room host.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlayerInfo {
    /// Seat identifier (e.g., `"p1"`).
    pub player_id: String,
    /// Display name chosen by the player.
    pub name: String,
    /// `true` once the player left or was kicked during an active match.
    pub forfeited: bool,
}

/// Messages sent from a WebSocket client to the server.
///
/// Uses an internal `"type"` tag so JSON payloads match the wire format directly.
///
/// # Examples
/// ```
/// use turn_core::ClientMessage;
///
/// let raw = r#"{"type":"Join","room_id":"ABCD","player_token":null,"name":"Ada"}"#;
/// let msg: ClientMessage = serde_json::from_str(raw).expect("valid ClientMessage JSON");
/// assert_eq!(
///     msg,
///     ClientMessage::Join {
///         room_id: "ABCD".to_string(),
///         player_token: None,
///         name: Some("Ada".to_string()),
///     }
/// );
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type")]
pub enum ClientMessage {
    /// Join an existing room (new seat when `player_token` is `None`, or reconnect with a token).
    Join {
        /// Public room identifier.
        room_id: String,
        /// Secret seat token issued on first join, if reconnecting.
        #[serde(default)]
        player_token: Option<String>,
        /// Display name. Optional: new seats default to `"Player N"`, and a
        /// reconnecting player who sends a name renames their seat.
        #[serde(default)]
        name: Option<String>,
    },
    /// Host request to transition a lobby into an active match.
    StartGame,
    /// Give up this seat. In the lobby the seat is freed; during an active
    /// match the player forfeits. The server replies with `Left` and closes
    /// the connection.
    Leave,
    /// Host request to remove another player (freed in the lobby, forfeited
    /// during an active match).
    Kick {
        /// Seat identifier of the player to remove.
        player_id: String,
    },
    /// Submit a game-specific action payload during an active match.
    Action {
        /// JSON value deserialized by the registered game into `Game::Action`.
        payload: Value,
    },
    /// Application-level heartbeat request.
    Ping,
}

/// Messages sent from the server to a WebSocket client.
///
/// Uses an internal `"type"` tag matching [`ClientMessage`].
///
/// # Examples
/// ```
/// use turn_core::{GameOutcome, ServerMessage};
///
/// let msg = ServerMessage::MatchEnded {
///     outcome: GameOutcome::Draw,
/// };
/// let json = serde_json::to_string(&msg).expect("ServerMessage serialization is infallible");
/// assert_eq!(json, r#"{"type":"MatchEnded","outcome":{"type":"Draw"}}"#);
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type")]
pub enum ServerMessage {
    /// Sent to a client after joining or reconnecting to a room.
    Joined {
        /// Assigned seat identifier (e.g., `"p1"`).
        player_id: String,
        /// Secret token for reclaiming this seat on reconnect.
        player_token: String,
        /// Registered game identifier of this room.
        game_id: String,
        /// The room's settings as chosen at creation (defaults filled in).
        settings: Value,
        /// Ordered roster of seats currently in the room.
        players: Vec<PlayerInfo>,
    },
    /// Broadcast to connected players when the roster changes (join, leave,
    /// kick, rename, or forfeit).
    PlayersUpdate {
        /// Updated ordered roster.
        players: Vec<PlayerInfo>,
    },
    /// Player-specific game view pushed on match start, action, or reconnect.
    StateUpdate {
        /// Serialized `Game::View` tailored for the receiving player.
        view: Value,
        /// Server clock when this view was sent, so clients can correct for
        /// clock skew when showing countdowns to deadlines in the view.
        server_time: Timestamp,
    },
    /// Sent to the acting player when an action fails validation or state constraints.
    ActionRejected {
        /// Explanation of why the action was rejected.
        reason: String,
    },
    /// Broadcast to connected players when a match reaches an outcome.
    MatchEnded {
        /// Final match outcome.
        outcome: GameOutcome,
    },
    /// Application-level heartbeat response to [`ClientMessage::Ping`].
    Pong,
    /// Confirms a [`ClientMessage::Leave`]; the server then closes the connection.
    Left,
    /// Sent to a player removed by the host; the server then closes the connection.
    Kicked,
    /// Protocol or room-level error message.
    Error {
        /// Human-readable error description.
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_message_roundtrip_examples() {
        let join: ClientMessage =
            serde_json::from_str(r#"{"type":"Join","room_id":"ABCD","player_token":null}"#)
                .unwrap();
        assert_eq!(
            join,
            ClientMessage::Join {
                room_id: "ABCD".into(),
                player_token: None,
                name: None,
            }
        );

        let join_omitted_token: ClientMessage =
            serde_json::from_str(r#"{"type":"Join","room_id":"ABCD"}"#).unwrap();
        assert_eq!(join_omitted_token, join);

        let start: ClientMessage = serde_json::from_str(r#"{"type":"StartGame"}"#).unwrap();
        assert_eq!(start, ClientMessage::StartGame);

        let action: ClientMessage =
            serde_json::from_str(r#"{"type":"Action","payload":{"cell":4}}"#).unwrap();
        assert_eq!(
            action,
            ClientMessage::Action {
                payload: serde_json::json!({"cell": 4}),
            }
        );

        let ping: ClientMessage = serde_json::from_str(r#"{"type":"Ping"}"#).unwrap();
        assert_eq!(ping, ClientMessage::Ping);

        let leave: ClientMessage = serde_json::from_str(r#"{"type":"Leave"}"#).unwrap();
        assert_eq!(leave, ClientMessage::Leave);

        let kick: ClientMessage =
            serde_json::from_str(r#"{"type":"Kick","player_id":"p2"}"#).unwrap();
        assert_eq!(
            kick,
            ClientMessage::Kick {
                player_id: "p2".into()
            }
        );
    }

    #[test]
    fn server_message_serialization_matches_spec() {
        let joined = ServerMessage::Joined {
            player_id: "p1".into(),
            player_token: "uuid-123".into(),
            game_id: "tictactoe".into(),
            settings: serde_json::json!({ "turn_seconds": 30 }),
            players: vec![PlayerInfo {
                player_id: "p1".into(),
                name: "Ada".into(),
                forfeited: false,
            }],
        };
        assert_eq!(
            serde_json::to_value(&joined).unwrap(),
            serde_json::json!({
                "type": "Joined",
                "player_id": "p1",
                "player_token": "uuid-123",
                "game_id": "tictactoe",
                "settings": { "turn_seconds": 30 },
                "players": [{ "player_id": "p1", "name": "Ada", "forfeited": false }],
            })
        );

        assert_eq!(
            serde_json::to_value(ServerMessage::Kicked).unwrap(),
            serde_json::json!({ "type": "Kicked" })
        );

        let update = ServerMessage::StateUpdate {
            view: serde_json::json!({ "board": [] }),
            server_time: Timestamp::from_millis(1_700_000_000_000),
        };
        assert_eq!(
            serde_json::to_value(&update).unwrap(),
            serde_json::json!({
                "type": "StateUpdate",
                "view": { "board": [] },
                "server_time": 1_700_000_000_000_u64,
            })
        );

        let rejected = ServerMessage::ActionRejected {
            reason: "Not your turn".into(),
        };
        assert_eq!(
            serde_json::to_value(&rejected).unwrap(),
            serde_json::json!({
                "type": "ActionRejected",
                "reason": "Not your turn",
            })
        );

        let ended = ServerMessage::MatchEnded {
            outcome: GameOutcome::Draw,
        };
        assert_eq!(
            serde_json::to_value(&ended).unwrap(),
            serde_json::json!({
                "type": "MatchEnded",
                "outcome": { "type": "Draw" },
            })
        );

        let err = ServerMessage::Error {
            message: "Room not found".into(),
        };
        assert_eq!(
            serde_json::to_value(&err).unwrap(),
            serde_json::json!({
                "type": "Error",
                "message": "Room not found",
            })
        );
    }
}
