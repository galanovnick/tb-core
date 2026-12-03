//! Turn-based game server core: dynamic game registry, room actors, WebSocket
//! transport, and SQLite WAL persistence.
//!
//! This crate is a library. A deployment binary registers its games and calls
//! [`server::run`]:
//!
//! ```no_run
//! use turn_server::{registry::GameRegistry, server::{ServerConfig, run}};
//!
//! # async fn example() -> Result<(), turn_server::server::ServerError> {
//! let mut registry = GameRegistry::new();
//! // registry.register::<my_game::MyGame>();
//! run(registry, ServerConfig::from_env()?).await
//! # }
//! ```

pub mod error;
pub mod registry;
pub mod room;
pub mod server;
pub mod storage;
pub mod ws;

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures_util::{SinkExt, StreamExt};
    use serde::{Deserialize, Serialize};
    use serde_json::json;
    use tempfile::TempDir;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };
    use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};
    use turn_core::{ClientMessage, Game, GameOutcome, PlayerInfo, ServerMessage, Timestamp};

    use tokio::sync::mpsc;

    use crate::{
        error::RoomError,
        registry::GameRegistry,
        room::{JoinRequest, JoinResult, RoomConfig, RoomManager, SessionRef},
        storage::Storage,
        ws::{AllowedOrigins, AppState, build_router},
    };

    struct MockGame;

    /// Optional per-turn timer: when it expires the turn passes to the next
    /// player. `stall` makes `on_deadline` misbehave by not advancing it.
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[serde(default, deny_unknown_fields)]
    struct MockSettings {
        turn_millis: Option<u64>,
        stall: bool,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct MockState {
        players: Vec<String>,
        turn_index: usize,
        moves: Vec<(String, i32)>,
        secrets: Vec<u64>,
        outcome: Option<GameOutcome>,
        #[serde(default)]
        forfeited: Vec<String>,
        settings: MockSettings,
        deadline: Option<Timestamp>,
        timeouts: u32,
    }

    impl MockState {
        /// Move to the next player who has not forfeited, restarting the timer from `now`.
        fn advance_turn(&mut self, now: Timestamp) {
            for _ in 0..self.players.len() {
                self.turn_index = (self.turn_index + 1) % self.players.len();
                if !self.forfeited.contains(&self.players[self.turn_index]) {
                    break;
                }
            }
            self.restart_timer(now);
        }

        fn restart_timer(&mut self, now: Timestamp) {
            self.deadline = self
                .settings
                .turn_millis
                .map(|ms| now.saturating_add(Duration::from_millis(ms)));
        }
    }

    #[derive(Debug, Deserialize)]
    #[serde(tag = "kind")]
    enum MockAction {
        Play { value: i32 },
        ForceDraw,
    }

    #[derive(Debug, Serialize, Deserialize, PartialEq)]
    struct MockView {
        viewer: String,
        my_secret: u64,
        current_turn: String,
        move_count: usize,
        last_value: Option<i32>,
        timeouts: u32,
    }

    impl Game for MockGame {
        type Settings = MockSettings;
        type State = MockState;
        type Action = MockAction;
        type View = MockView;

        fn id() -> &'static str {
            "mock_game"
        }

        fn min_players() -> usize {
            2
        }

        fn max_players() -> usize {
            3
        }

        fn initial_state(
            players: &[String],
            settings: &Self::Settings,
            seed: u64,
            now: Timestamp,
        ) -> Self::State {
            let secrets = players
                .iter()
                .enumerate()
                .map(|(idx, _)| seed.wrapping_add((idx as u64 + 1) * 1000))
                .collect();
            let mut state = MockState {
                players: players.to_vec(),
                turn_index: 0,
                moves: Vec::new(),
                secrets,
                outcome: None,
                forfeited: Vec::new(),
                settings: settings.clone(),
                deadline: None,
                timeouts: 0,
            };
            state.restart_timer(now);
            state
        }

        fn validate_settings(settings: &Self::Settings) -> Result<(), String> {
            match settings.turn_millis {
                Some(ms) if ms < 20 => Err("turn_millis must be at least 20".to_string()),
                _ => Ok(()),
            }
        }

        fn deadline(state: &Self::State) -> Option<Timestamp> {
            state.deadline.filter(|_| state.outcome.is_none())
        }

        fn on_deadline(state: &mut Self::State, due: Timestamp) {
            if state.settings.stall {
                return;
            }
            state.timeouts += 1;
            state.advance_turn(due);
        }

        fn validate(
            state: &Self::State,
            player_id: &str,
            action: &Self::Action,
        ) -> Result<(), String> {
            let expected = &state.players[state.turn_index];
            if expected != player_id {
                return Err("Not your turn".to_string());
            }
            match action {
                MockAction::Play { value } if *value <= 0 => {
                    Err("Value must be positive".to_string())
                }
                MockAction::Play { .. } | MockAction::ForceDraw => Ok(()),
            }
        }

        fn apply(state: &mut Self::State, player_id: &str, action: Self::Action, now: Timestamp) {
            match action {
                MockAction::Play { value } => {
                    state.moves.push((player_id.to_string(), value));
                    if value == 9 {
                        state.outcome = Some(GameOutcome::Winner(player_id.to_string()));
                    } else if state.moves.len() >= 6 {
                        state.outcome = Some(GameOutcome::Draw);
                    } else {
                        state.advance_turn(now);
                    }
                }
                MockAction::ForceDraw => {
                    state.outcome = Some(GameOutcome::Draw);
                }
            }
        }

        fn player_view(state: &Self::State, player_id: &str) -> Self::View {
            let seat_idx = state
                .players
                .iter()
                .position(|p| p == player_id)
                .unwrap_or(0);
            MockView {
                viewer: player_id.to_string(),
                my_secret: state.secrets[seat_idx],
                current_turn: state.players[state.turn_index].clone(),
                move_count: state.moves.len(),
                last_value: state.moves.last().map(|(_, v)| *v),
                timeouts: state.timeouts,
            }
        }

        fn outcome(state: &Self::State) -> Option<GameOutcome> {
            state.outcome.clone()
        }

        fn forfeit(state: &mut Self::State, player_id: &str, now: Timestamp) {
            state.forfeited.push(player_id.to_string());
            if state.players[state.turn_index] == player_id {
                state.advance_turn(now);
            }
        }
    }

    type WsClient = WebSocketStream<MaybeTlsStream<TcpStream>>;

    struct TestServer {
        addr: std::net::SocketAddr,
        manager: RoomManager,
        _temp_dir: TempDir,
    }

    async fn spawn_test_server(config: RoomConfig) -> TestServer {
        spawn_test_server_with(config, |state| state).await
    }

    /// Start a server whose `AppState` is adjusted by `configure` (origins, static files).
    async fn spawn_test_server_with(
        config: RoomConfig,
        configure: impl FnOnce(AppState) -> AppState,
    ) -> TestServer {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("test.db");
        let db_url = format!("sqlite://{}", db_path.display());

        let storage = Storage::connect(&db_url).await.unwrap();
        let mut registry = GameRegistry::new();
        registry.register::<MockGame>();

        let manager = RoomManager::new(registry, storage, config);
        let router = build_router(configure(AppState::new(manager.clone())));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });

        TestServer {
            addr,
            manager,
            _temp_dir: temp_dir,
        }
    }

    async fn http_request(
        addr: std::net::SocketAddr,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> (u16, String) {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let payload = body.unwrap_or("");
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
            payload.len()
        );
        stream.write_all(req.as_bytes()).await.unwrap();

        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        let response = String::from_utf8(raw).unwrap();
        let (head, body_part) = response.split_once("\r\n\r\n").unwrap();
        let status_line = head.lines().next().unwrap();
        let status_code: u16 = status_line
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        (status_code, body_part.to_string())
    }

    async fn create_room_http(addr: std::net::SocketAddr, game_id: &str) -> String {
        let body = json!({ "game_id": game_id }).to_string();
        let (status, resp) = http_request(addr, "POST", "/rooms", Some(&body)).await;
        assert_eq!(status, 201, "unexpected status {status}: {resp}");
        let parsed: serde_json::Value = serde_json::from_str(&resp).unwrap();
        parsed["room_id"].as_str().unwrap().to_string()
    }

    fn ids(players: &[PlayerInfo]) -> Vec<&str> {
        players.iter().map(|p| p.player_id.as_str()).collect()
    }

    async fn join_ws(
        addr: std::net::SocketAddr,
        room_id: &str,
        name: Option<&str>,
        token: Option<String>,
    ) -> WsClient {
        let mut ws = connect_ws(addr).await;
        send_msg(
            &mut ws,
            &ClientMessage::Join {
                room_id: room_id.to_string(),
                player_token: token,
                name: name.map(str::to_string),
            },
        )
        .await;
        ws
    }

    /// Wait for the server to close `ws`, skipping nothing: the next frame must be a close.
    async fn expect_closed(ws: &mut WsClient) {
        let frame = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .expect("timed out waiting for close");
        assert!(
            matches!(frame, Some(Ok(Message::Close(_))) | None),
            "expected close, got {frame:?}"
        );
    }

    async fn expect_roster(ws: &mut WsClient) -> Vec<PlayerInfo> {
        match recv_msg(ws).await {
            ServerMessage::PlayersUpdate { players } => players,
            other => panic!("expected PlayersUpdate, got {other:?}"),
        }
    }

    async fn expect_view(ws: &mut WsClient) -> MockView {
        match recv_msg(ws).await {
            ServerMessage::StateUpdate { view, .. } => serde_json::from_value(view).unwrap(),
            other => panic!("expected StateUpdate, got {other:?}"),
        }
    }

    async fn connect_ws(addr: std::net::SocketAddr) -> WsClient {
        let url = format!("ws://{addr}/ws");
        let (ws, _) = connect_async(url).await.unwrap();
        ws
    }

    async fn send_msg(ws: &mut WsClient, msg: &ClientMessage) {
        let text = serde_json::to_string(msg).unwrap();
        ws.send(Message::Text(text.into())).await.unwrap();
    }

    async fn recv_msg(ws: &mut WsClient) -> ServerMessage {
        loop {
            let next = tokio::time::timeout(Duration::from_secs(3), ws.next())
                .await
                .expect("timed out waiting for server message")
                .expect("websocket stream closed")
                .expect("websocket error");

            match next {
                Message::Text(text) => return serde_json::from_str(&text).unwrap(),
                Message::Ping(_) | Message::Pong(_) => continue,
                other => panic!("unexpected ws frame: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn sqlite_uses_wal_mode_on_disk() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("wal_check.db");
        let storage = Storage::connect(&format!("sqlite://{}", db_path.display()))
            .await
            .unwrap();
        let mode = storage.journal_mode().await.unwrap();
        assert_eq!(mode.to_lowercase(), "wal");
    }

    #[tokio::test]
    async fn http_endpoints_health_games_and_bad_room() {
        let server = spawn_test_server(RoomConfig::default()).await;

        let (status, health) = http_request(server.addr, "GET", "/health", None).await;
        assert_eq!(status, 200);
        assert!(health.contains("ok"));

        let (status, games_body) = http_request(server.addr, "GET", "/games", None).await;
        assert_eq!(status, 200);
        let games_json: serde_json::Value = serde_json::from_str(&games_body).unwrap();
        assert_eq!(games_json["games"][0]["id"], "mock_game");

        let bad_body = json!({ "game_id": "nonexistent" }).to_string();
        let (status, _) = http_request(server.addr, "POST", "/rooms", Some(&bad_body)).await;
        assert_eq!(status, 400);
    }

    #[tokio::test]
    async fn full_match_lifecycle_join_invalid_move_hidden_views_and_win() {
        let server = spawn_test_server(RoomConfig::default()).await;
        let room_id = create_room_http(server.addr, "mock_game").await;

        let mut ws1 = connect_ws(server.addr).await;
        send_msg(&mut ws1, &ClientMessage::Ping).await;
        assert_eq!(recv_msg(&mut ws1).await, ServerMessage::Pong);

        // Missing room error check
        let mut ws_err = connect_ws(server.addr).await;
        send_msg(
            &mut ws_err,
            &ClientMessage::Join {
                room_id: "NOPE00".into(),
                player_token: None,
                name: None,
            },
        )
        .await;
        assert_eq!(
            recv_msg(&mut ws_err).await,
            ServerMessage::Error {
                message: "Room not found".into()
            }
        );

        // Player 1 joins
        send_msg(
            &mut ws1,
            &ClientMessage::Join {
                room_id: room_id.clone(),
                player_token: None,
                name: None,
            },
        )
        .await;
        let p1_token = match recv_msg(&mut ws1).await {
            ServerMessage::Joined {
                player_id,
                player_token,
                players,
                ..
            } => {
                assert_eq!(player_id, "p1");
                assert_eq!(ids(&players), vec!["p1"]);
                player_token
            }
            other => panic!("expected Joined, got {other:?}"),
        };
        assert!(!p1_token.is_empty());

        // Cannot start below min_players
        send_msg(&mut ws1, &ClientMessage::StartGame).await;
        assert_eq!(
            recv_msg(&mut ws1).await,
            ServerMessage::Error {
                message: "Not enough players to start".into()
            }
        );

        // Player 2 joins
        let mut ws2 = connect_ws(server.addr).await;
        send_msg(
            &mut ws2,
            &ClientMessage::Join {
                room_id: room_id.clone(),
                player_token: None,
                name: None,
            },
        )
        .await;
        match recv_msg(&mut ws2).await {
            ServerMessage::Joined {
                player_id, players, ..
            } => {
                assert_eq!(player_id, "p2");
                assert_eq!(ids(&players), vec!["p1", "p2"]);
            }
            other => panic!("expected Joined for p2, got {other:?}"),
        }
        match recv_msg(&mut ws1).await {
            ServerMessage::PlayersUpdate { players } => {
                assert_eq!(ids(&players), vec!["p1", "p2"]);
            }
            other => panic!("expected PlayersUpdate, got {other:?}"),
        }

        // Non-host cannot start
        send_msg(&mut ws2, &ClientMessage::StartGame).await;
        assert_eq!(
            recv_msg(&mut ws2).await,
            ServerMessage::Error {
                message: "Only the host can start the game".into()
            }
        );

        // Host starts the match
        send_msg(&mut ws1, &ClientMessage::StartGame).await;
        let view1: MockView = match recv_msg(&mut ws1).await {
            ServerMessage::StateUpdate { view, .. } => serde_json::from_value(view).unwrap(),
            other => panic!("expected StateUpdate for p1, got {other:?}"),
        };
        let view2: MockView = match recv_msg(&mut ws2).await {
            ServerMessage::StateUpdate { view, .. } => serde_json::from_value(view).unwrap(),
            other => panic!("expected StateUpdate for p2, got {other:?}"),
        };
        assert_eq!(view1.viewer, "p1");
        assert_eq!(view2.viewer, "p2");
        assert_ne!(view1.my_secret, view2.my_secret);
        assert_eq!(view1.current_turn, "p1");

        // Out-of-turn action by p2 is rejected
        send_msg(
            &mut ws2,
            &ClientMessage::Action {
                payload: json!({ "kind": "Play", "value": 3 }),
            },
        )
        .await;
        assert_eq!(
            recv_msg(&mut ws2).await,
            ServerMessage::ActionRejected {
                reason: "Not your turn".into()
            }
        );

        // Invalid move by p1 is rejected
        send_msg(
            &mut ws1,
            &ClientMessage::Action {
                payload: json!({ "kind": "Play", "value": -5 }),
            },
        )
        .await;
        assert_eq!(
            recv_msg(&mut ws1).await,
            ServerMessage::ActionRejected {
                reason: "Value must be positive".into()
            }
        );

        // Malformed action JSON is rejected cleanly
        send_msg(
            &mut ws1,
            &ClientMessage::Action {
                payload: json!({ "unknown": true }),
            },
        )
        .await;
        match recv_msg(&mut ws1).await {
            ServerMessage::ActionRejected { reason } => {
                assert!(reason.contains("invalid action payload"));
            }
            other => panic!("expected ActionRejected, got {other:?}"),
        }

        // Valid move by p1
        send_msg(
            &mut ws1,
            &ClientMessage::Action {
                payload: json!({ "kind": "Play", "value": 4 }),
            },
        )
        .await;
        let v1_after: MockView = match recv_msg(&mut ws1).await {
            ServerMessage::StateUpdate { view, .. } => serde_json::from_value(view).unwrap(),
            other => panic!("expected StateUpdate, got {other:?}"),
        };
        let v2_after: MockView = match recv_msg(&mut ws2).await {
            ServerMessage::StateUpdate { view, .. } => serde_json::from_value(view).unwrap(),
            other => panic!("expected StateUpdate, got {other:?}"),
        };
        assert_eq!(v1_after.move_count, 1);
        assert_eq!(v1_after.last_value, Some(4));
        assert_eq!(v2_after.current_turn, "p2");

        // Winning move by p2
        send_msg(
            &mut ws2,
            &ClientMessage::Action {
                payload: json!({ "kind": "Play", "value": 9 }),
            },
        )
        .await;
        assert!(matches!(
            recv_msg(&mut ws1).await,
            ServerMessage::StateUpdate { .. }
        ));
        assert!(matches!(
            recv_msg(&mut ws2).await,
            ServerMessage::StateUpdate { .. }
        ));
        assert_eq!(
            recv_msg(&mut ws1).await,
            ServerMessage::MatchEnded {
                outcome: GameOutcome::Winner("p2".into())
            }
        );
        assert_eq!(
            recv_msg(&mut ws2).await,
            ServerMessage::MatchEnded {
                outcome: GameOutcome::Winner("p2".into())
            }
        );

        // Actions after match ended are rejected
        send_msg(
            &mut ws1,
            &ClientMessage::Action {
                payload: json!({ "kind": "Play", "value": 1 }),
            },
        )
        .await;
        assert_eq!(
            recv_msg(&mut ws1).await,
            ServerMessage::ActionRejected {
                reason: "Match is not active".into()
            }
        );
    }

    #[tokio::test]
    async fn autostart_on_max_players_and_draw_outcome() {
        let server = spawn_test_server(RoomConfig::default()).await;
        let room_id = create_room_http(server.addr, "mock_game").await;

        let mut ws1 = connect_ws(server.addr).await;
        let mut ws2 = connect_ws(server.addr).await;
        let mut ws3 = connect_ws(server.addr).await;

        send_msg(
            &mut ws1,
            &ClientMessage::Join {
                room_id: room_id.clone(),
                player_token: None,
                name: None,
            },
        )
        .await;
        assert!(matches!(
            recv_msg(&mut ws1).await,
            ServerMessage::Joined { .. }
        ));

        send_msg(
            &mut ws2,
            &ClientMessage::Join {
                room_id: room_id.clone(),
                player_token: None,
                name: None,
            },
        )
        .await;
        assert!(matches!(
            recv_msg(&mut ws2).await,
            ServerMessage::Joined { .. }
        ));
        assert!(matches!(
            recv_msg(&mut ws1).await,
            ServerMessage::PlayersUpdate { .. }
        ));

        // Joining the 3rd (max) player auto-starts the match
        send_msg(
            &mut ws3,
            &ClientMessage::Join {
                room_id,
                player_token: None,
                name: None,
            },
        )
        .await;
        assert!(matches!(
            recv_msg(&mut ws3).await,
            ServerMessage::Joined { .. }
        ));
        assert!(matches!(
            recv_msg(&mut ws1).await,
            ServerMessage::PlayersUpdate { .. }
        ));
        assert!(matches!(
            recv_msg(&mut ws2).await,
            ServerMessage::PlayersUpdate { .. }
        ));

        for ws in [&mut ws1, &mut ws2, &mut ws3] {
            assert!(matches!(
                recv_msg(ws).await,
                ServerMessage::StateUpdate { .. }
            ));
        }

        // Player 1 forces a draw
        send_msg(
            &mut ws1,
            &ClientMessage::Action {
                payload: json!({ "kind": "ForceDraw" }),
            },
        )
        .await;

        for ws in [&mut ws1, &mut ws2, &mut ws3] {
            assert!(matches!(
                recv_msg(ws).await,
                ServerMessage::StateUpdate { .. }
            ));
            assert_eq!(
                recv_msg(ws).await,
                ServerMessage::MatchEnded {
                    outcome: GameOutcome::Draw
                }
            );
        }
    }

    #[tokio::test]
    async fn idle_eviction_and_sqlite_reload_on_reconnect() {
        let config = RoomConfig {
            idle_timeout: Duration::from_secs(60),
            empty_eviction_delay: Duration::from_millis(50),
            finished_eviction_delay: Duration::from_millis(50),
        };
        let server = spawn_test_server(config).await;
        let room_id = create_room_http(server.addr, "mock_game").await;

        let mut ws1 = connect_ws(server.addr).await;
        send_msg(
            &mut ws1,
            &ClientMessage::Join {
                room_id: room_id.clone(),
                player_token: None,
                name: None,
            },
        )
        .await;
        let token1 = match recv_msg(&mut ws1).await {
            ServerMessage::Joined { player_token, .. } => player_token,
            other => panic!("expected Joined, got {other:?}"),
        };

        let mut ws2 = connect_ws(server.addr).await;
        send_msg(
            &mut ws2,
            &ClientMessage::Join {
                room_id: room_id.clone(),
                player_token: None,
                name: None,
            },
        )
        .await;
        let token2 = match recv_msg(&mut ws2).await {
            ServerMessage::Joined { player_token, .. } => player_token,
            other => panic!("expected Joined, got {other:?}"),
        };
        let _ = recv_msg(&mut ws1).await; // PlayersUpdate

        // Start game and make one move
        send_msg(&mut ws1, &ClientMessage::StartGame).await;
        let _ = recv_msg(&mut ws1).await;
        let _ = recv_msg(&mut ws2).await;

        send_msg(
            &mut ws1,
            &ClientMessage::Action {
                payload: json!({ "kind": "Play", "value": 7 }),
            },
        )
        .await;
        let _ = recv_msg(&mut ws1).await;
        let _ = recv_msg(&mut ws2).await;

        assert!(server.manager.is_room_in_memory(&room_id));

        // Drop all connections to trigger empty eviction
        let _ = ws1.close(None).await;
        let _ = ws2.close(None).await;
        drop(ws1);
        drop(ws2);

        tokio::time::timeout(Duration::from_secs(2), async {
            while server.manager.is_room_in_memory(&room_id) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("room was not evicted from memory");
        assert_eq!(server.manager.active_room_count(), 0);

        // Wrong token fails cleanly
        let mut bad_ws = connect_ws(server.addr).await;
        send_msg(
            &mut bad_ws,
            &ClientMessage::Join {
                room_id: room_id.clone(),
                player_token: Some("wrong-token".into()),
                name: None,
            },
        )
        .await;
        assert_eq!(
            recv_msg(&mut bad_ws).await,
            ServerMessage::Error {
                message: "Invalid player token".into()
            }
        );

        // Reconnect p1 with valid token -> reloads room from SQLite transparently
        let mut ws1_re = connect_ws(server.addr).await;
        send_msg(
            &mut ws1_re,
            &ClientMessage::Join {
                room_id: room_id.clone(),
                player_token: Some(token1),
                name: None,
            },
        )
        .await;
        match recv_msg(&mut ws1_re).await {
            ServerMessage::Joined {
                player_id, players, ..
            } => {
                assert_eq!(player_id, "p1");
                assert_eq!(ids(&players), vec!["p1", "p2"]);
            }
            other => panic!("expected Joined on reconnect, got {other:?}"),
        }
        let reloaded_view: MockView = match recv_msg(&mut ws1_re).await {
            ServerMessage::StateUpdate { view, .. } => serde_json::from_value(view).unwrap(),
            other => panic!("expected StateUpdate on reconnect, got {other:?}"),
        };
        assert_eq!(reloaded_view.move_count, 1);
        assert_eq!(reloaded_view.last_value, Some(7));
        assert_eq!(reloaded_view.current_turn, "p2");
        assert!(server.manager.is_room_in_memory(&room_id));

        // Reconnect p2 and finish the match
        let mut ws2_re = connect_ws(server.addr).await;
        send_msg(
            &mut ws2_re,
            &ClientMessage::Join {
                room_id,
                player_token: Some(token2),
                name: None,
            },
        )
        .await;
        let _ = recv_msg(&mut ws2_re).await; // Joined
        let _ = recv_msg(&mut ws2_re).await; // StateUpdate

        send_msg(
            &mut ws2_re,
            &ClientMessage::Action {
                payload: json!({ "kind": "Play", "value": 9 }),
            },
        )
        .await;
        let _ = recv_msg(&mut ws1_re).await;
        let _ = recv_msg(&mut ws2_re).await;
        assert_eq!(
            recv_msg(&mut ws1_re).await,
            ServerMessage::MatchEnded {
                outcome: GameOutcome::Winner("p2".into())
            }
        );
        assert_eq!(
            recv_msg(&mut ws2_re).await,
            ServerMessage::MatchEnded {
                outcome: GameOutcome::Winner("p2".into())
            }
        );
    }

    async fn join_with_channel(
        manager: &RoomManager,
        room_id: &str,
        sender: mpsc::Sender<ServerMessage>,
    ) -> Result<JoinResult, RoomError> {
        manager
            .join_room(JoinRequest {
                room_id: room_id.to_string(),
                player_token: None,
                name: None,
                sender,
            })
            .await
    }

    async fn recv_channel(rx: &mut mpsc::Receiver<ServerMessage>) -> Option<ServerMessage> {
        tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("timed out waiting for room message")
    }

    #[tokio::test]
    async fn slow_client_is_dropped_without_stalling_room() {
        let server = spawn_test_server(RoomConfig::default()).await;
        let room_id = server
            .manager
            .create_room("mock_game", None)
            .await
            .unwrap()
            .room_id;

        let (host_tx, mut host_rx) = mpsc::channel(64);
        let JoinResult::Accepted {
            conn_id: host_conn, ..
        } = join_with_channel(&server.manager, &room_id, host_tx)
            .await
            .unwrap()
        else {
            panic!("host join rejected");
        };
        assert!(matches!(
            recv_channel(&mut host_rx).await,
            Some(ServerMessage::Joined { .. })
        ));

        // p2's buffer holds one message and is never drained until the end.
        let (slow_tx, mut slow_rx) = mpsc::channel(1);
        let JoinResult::Accepted { .. } = join_with_channel(&server.manager, &room_id, slow_tx)
            .await
            .unwrap()
        else {
            panic!("slow join rejected");
        };
        assert!(matches!(
            recv_channel(&mut host_rx).await,
            Some(ServerMessage::PlayersUpdate { .. })
        ));

        // Starting broadcasts a view to the full p2 buffer; the room must not stall.
        let host = SessionRef {
            room_id: &room_id,
            player_id: "p1",
            conn_id: host_conn,
        };
        server.manager.send_start_game(&host).await.unwrap();
        assert!(matches!(
            recv_channel(&mut host_rx).await,
            Some(ServerMessage::StateUpdate { .. })
        ));

        server
            .manager
            .send_action(&host, json!({ "kind": "Play", "value": 3 }))
            .await
            .unwrap();
        let Some(ServerMessage::StateUpdate { view, .. }) = recv_channel(&mut host_rx).await else {
            panic!("host did not receive StateUpdate after action");
        };
        let view: MockView = serde_json::from_value(view).unwrap();
        assert_eq!(view.move_count, 1);

        // The slow client got its Joined message, then the room released it.
        assert!(matches!(
            recv_channel(&mut slow_rx).await,
            Some(ServerMessage::Joined { .. })
        ));
        assert_eq!(recv_channel(&mut slow_rx).await, None);
    }

    #[tokio::test]
    async fn idle_eviction_closes_connected_sockets_and_allows_rejoin() {
        let config = RoomConfig {
            idle_timeout: Duration::from_millis(200),
            empty_eviction_delay: Duration::from_secs(60),
            finished_eviction_delay: Duration::from_secs(60),
        };
        let server = spawn_test_server(config).await;
        let room_id = create_room_http(server.addr, "mock_game").await;

        let mut ws1 = connect_ws(server.addr).await;
        send_msg(
            &mut ws1,
            &ClientMessage::Join {
                room_id: room_id.clone(),
                player_token: None,
                name: None,
            },
        )
        .await;
        let ServerMessage::Joined {
            player_token: token1,
            ..
        } = recv_msg(&mut ws1).await
        else {
            panic!("expected Joined");
        };

        let mut ws2 = connect_ws(server.addr).await;
        send_msg(
            &mut ws2,
            &ClientMessage::Join {
                room_id: room_id.clone(),
                player_token: None,
                name: None,
            },
        )
        .await;
        let _ = recv_msg(&mut ws2).await; // Joined
        let _ = recv_msg(&mut ws1).await; // PlayersUpdate

        send_msg(&mut ws1, &ClientMessage::StartGame).await;
        let _ = recv_msg(&mut ws1).await; // StateUpdate
        let _ = recv_msg(&mut ws2).await; // StateUpdate

        // Both players stay connected but idle; the room is evicted and the
        // server tells each socket to reconnect instead of going silent.
        for ws in [&mut ws1, &mut ws2] {
            match recv_msg(ws).await {
                ServerMessage::Error { message } => {
                    assert!(message.contains("reconnect"), "unexpected: {message}");
                }
                other => panic!("expected detach Error, got {other:?}"),
            }
            let frame = tokio::time::timeout(Duration::from_secs(3), ws.next())
                .await
                .expect("timed out waiting for close");
            assert!(
                matches!(frame, Some(Ok(Message::Close(_))) | None),
                "expected close, got {frame:?}"
            );
        }
        assert!(!server.manager.is_room_in_memory(&room_id));

        let mut ws1_re = connect_ws(server.addr).await;
        send_msg(
            &mut ws1_re,
            &ClientMessage::Join {
                room_id,
                player_token: Some(token1),
                name: None,
            },
        )
        .await;
        assert!(matches!(
            recv_msg(&mut ws1_re).await,
            ServerMessage::Joined { .. }
        ));
        assert!(matches!(
            recv_msg(&mut ws1_re).await,
            ServerMessage::StateUpdate { .. }
        ));
    }

    #[tokio::test]
    async fn load_locks_are_released_after_lookup() {
        let server = spawn_test_server(RoomConfig::default()).await;

        for idx in 0..20 {
            let (tx, _rx) = mpsc::channel(4);
            let result = join_with_channel(&server.manager, &format!("NOPE{idx}"), tx).await;
            assert!(matches!(result, Err(RoomError::RoomNotFound(_))));
        }
        assert_eq!(server.manager.load_lock_count(), 0);

        let room_id = server
            .manager
            .create_room("mock_game", None)
            .await
            .unwrap()
            .room_id;
        let (tx, _rx) = mpsc::channel(4);
        let result = join_with_channel(&server.manager, &room_id, tx).await;
        assert!(matches!(result, Ok(JoinResult::Accepted { .. })));
        assert_eq!(server.manager.load_lock_count(), 0);
    }

    #[tokio::test]
    async fn names_are_validated_defaulted_and_renamable() {
        let server = spawn_test_server(RoomConfig::default()).await;
        let room_id = create_room_http(server.addr, "mock_game").await;

        let mut ws1 = join_ws(server.addr, &room_id, Some("  Ada  "), None).await;
        let ServerMessage::Joined {
            players,
            player_token: token1,
            ..
        } = recv_msg(&mut ws1).await
        else {
            panic!("expected Joined");
        };
        assert_eq!(players[0].name, "Ada");

        let mut ws2 = join_ws(server.addr, &room_id, None, None).await;
        let ServerMessage::Joined { players, .. } = recv_msg(&mut ws2).await else {
            panic!("expected Joined");
        };
        assert_eq!(players[1].name, "Player 2");
        let _ = expect_roster(&mut ws1).await;

        let too_long = "x".repeat(25);
        let mut bad = join_ws(server.addr, &room_id, Some(&too_long), None).await;
        assert_eq!(
            recv_msg(&mut bad).await,
            ServerMessage::Error {
                message: "Name must be 1-24 characters".into()
            }
        );

        // Reconnecting with a new name renames the seat for everyone.
        drop(ws1);
        let mut ws1_re = join_ws(server.addr, &room_id, Some("Grace"), Some(token1)).await;
        let ServerMessage::Joined { players, .. } = recv_msg(&mut ws1_re).await else {
            panic!("expected Joined");
        };
        assert_eq!(players[0].name, "Grace");
        assert_eq!(expect_roster(&mut ws2).await[0].name, "Grace");
    }

    #[tokio::test]
    async fn lobby_kick_and_leave_free_seats_and_pass_host() {
        let server = spawn_test_server(RoomConfig::default()).await;
        let room_id = create_room_http(server.addr, "mock_game").await;

        let mut ws1 = join_ws(server.addr, &room_id, None, None).await;
        let _ = recv_msg(&mut ws1).await; // Joined
        let mut ws2 = join_ws(server.addr, &room_id, None, None).await;
        let ServerMessage::Joined {
            player_token: token2,
            ..
        } = recv_msg(&mut ws2).await
        else {
            panic!("expected Joined");
        };
        let _ = expect_roster(&mut ws1).await;

        send_msg(
            &mut ws2,
            &ClientMessage::Kick {
                player_id: "p1".into(),
            },
        )
        .await;
        assert_eq!(
            recv_msg(&mut ws2).await,
            ServerMessage::Error {
                message: "Only the host can kick players".into()
            }
        );

        send_msg(
            &mut ws1,
            &ClientMessage::Kick {
                player_id: "p2".into(),
            },
        )
        .await;
        assert_eq!(recv_msg(&mut ws2).await, ServerMessage::Kicked);
        expect_closed(&mut ws2).await;
        assert_eq!(ids(&expect_roster(&mut ws1).await), vec!["p1"]);

        // The kicked seat is gone, so its token no longer works.
        let mut ws2_re = join_ws(server.addr, &room_id, None, Some(token2)).await;
        assert_eq!(
            recv_msg(&mut ws2_re).await,
            ServerMessage::Error {
                message: "Invalid player token".into()
            }
        );

        // A newcomer reuses the freed `p2` ID instead of colliding.
        let mut ws3 = join_ws(server.addr, &room_id, None, None).await;
        let ServerMessage::Joined { player_id, .. } = recv_msg(&mut ws3).await else {
            panic!("expected Joined");
        };
        assert_eq!(player_id, "p2");
        let _ = expect_roster(&mut ws1).await;

        // When the host leaves, the next seat becomes host.
        send_msg(&mut ws1, &ClientMessage::Leave).await;
        assert_eq!(recv_msg(&mut ws1).await, ServerMessage::Left);
        expect_closed(&mut ws1).await;
        assert_eq!(ids(&expect_roster(&mut ws3).await), vec!["p2"]);

        send_msg(&mut ws3, &ClientMessage::StartGame).await;
        assert_eq!(
            recv_msg(&mut ws3).await,
            ServerMessage::Error {
                message: "Not enough players to start".into()
            }
        );
    }

    #[tokio::test]
    async fn leaving_two_player_match_forfeits_to_opponent() {
        let server = spawn_test_server(RoomConfig::default()).await;
        let room_id = create_room_http(server.addr, "mock_game").await;

        let mut ws1 = join_ws(server.addr, &room_id, None, None).await;
        let _ = recv_msg(&mut ws1).await;
        let mut ws2 = join_ws(server.addr, &room_id, None, None).await;
        let ServerMessage::Joined {
            player_token: token2,
            ..
        } = recv_msg(&mut ws2).await
        else {
            panic!("expected Joined");
        };
        let _ = expect_roster(&mut ws1).await;
        send_msg(&mut ws1, &ClientMessage::StartGame).await;
        let _ = expect_view(&mut ws1).await;
        let _ = expect_view(&mut ws2).await;

        send_msg(&mut ws2, &ClientMessage::Leave).await;
        assert_eq!(recv_msg(&mut ws2).await, ServerMessage::Left);
        expect_closed(&mut ws2).await;

        let roster = expect_roster(&mut ws1).await;
        assert!(roster[1].forfeited);
        let _ = expect_view(&mut ws1).await;
        let winner = ServerMessage::MatchEnded {
            outcome: GameOutcome::Winner("p1".into()),
        };
        assert_eq!(recv_msg(&mut ws1).await, winner);

        // The forfeited player can still reconnect to see the result.
        let mut ws2_re = join_ws(server.addr, &room_id, None, Some(token2)).await;
        assert!(matches!(
            recv_msg(&mut ws2_re).await,
            ServerMessage::Joined { .. }
        ));
        let _ = expect_view(&mut ws2_re).await;
        assert_eq!(recv_msg(&mut ws2_re).await, winner);
    }

    #[tokio::test]
    async fn kicking_in_three_player_match_skips_forfeited_turns() {
        let server = spawn_test_server(RoomConfig::default()).await;
        let room_id = create_room_http(server.addr, "mock_game").await;

        let mut ws1 = join_ws(server.addr, &room_id, None, None).await;
        let _ = recv_msg(&mut ws1).await; // Joined
        let mut ws2 = join_ws(server.addr, &room_id, None, None).await;
        let ServerMessage::Joined {
            player_token: token2,
            ..
        } = recv_msg(&mut ws2).await
        else {
            panic!("expected Joined");
        };
        let _ = expect_roster(&mut ws1).await;
        // Third seat fills the room and auto-starts the match.
        let mut ws3 = join_ws(server.addr, &room_id, None, None).await;
        let _ = recv_msg(&mut ws3).await; // Joined
        let _ = expect_roster(&mut ws1).await;
        let _ = expect_roster(&mut ws2).await;
        for ws in [&mut ws1, &mut ws2, &mut ws3] {
            let _ = expect_view(ws).await;
        }

        send_msg(
            &mut ws1,
            &ClientMessage::Action {
                payload: json!({ "kind": "Play", "value": 1 }),
            },
        )
        .await;
        for ws in [&mut ws1, &mut ws2, &mut ws3] {
            assert_eq!(expect_view(ws).await.current_turn, "p2");
        }

        send_msg(
            &mut ws1,
            &ClientMessage::Kick {
                player_id: "p2".into(),
            },
        )
        .await;
        assert_eq!(recv_msg(&mut ws2).await, ServerMessage::Kicked);
        expect_closed(&mut ws2).await;
        for ws in [&mut ws1, &mut ws3] {
            assert!(expect_roster(ws).await[1].forfeited);
            // Two players remain, so the match continues with p2's turn skipped.
            assert_eq!(expect_view(ws).await.current_turn, "p3");
        }

        // A forfeited player may watch but not act.
        let mut ws2_re = join_ws(server.addr, &room_id, None, Some(token2)).await;
        let _ = recv_msg(&mut ws2_re).await; // Joined
        let _ = expect_view(&mut ws2_re).await;
        send_msg(
            &mut ws2_re,
            &ClientMessage::Action {
                payload: json!({ "kind": "Play", "value": 2 }),
            },
        )
        .await;
        assert_eq!(
            recv_msg(&mut ws2_re).await,
            ServerMessage::ActionRejected {
                reason: "You have forfeited this match".into()
            }
        );

        send_msg(
            &mut ws3,
            &ClientMessage::Action {
                payload: json!({ "kind": "Play", "value": 9 }),
            },
        )
        .await;
        let _ = expect_view(&mut ws3).await;
        assert_eq!(
            recv_msg(&mut ws3).await,
            ServerMessage::MatchEnded {
                outcome: GameOutcome::Winner("p3".into())
            }
        );
    }

    async fn raw_http(addr: std::net::SocketAddr, request: &str) -> String {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        String::from_utf8(raw).unwrap().to_ascii_lowercase()
    }

    #[tokio::test]
    async fn cors_and_websocket_origin_follow_allow_list() {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;

        let origins = AllowedOrigins::parse("https://good.example").unwrap();
        let server = spawn_test_server_with(RoomConfig::default(), move |state| {
            state.with_allowed_origins(origins)
        })
        .await;
        let addr = server.addr;

        let preflight = |origin: &str| {
            format!(
                "OPTIONS /rooms HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nOrigin: {origin}\r\nAccess-Control-Request-Method: POST\r\nAccess-Control-Request-Headers: content-type\r\n\r\n"
            )
        };
        let good = raw_http(addr, &preflight("https://good.example")).await;
        assert!(
            good.contains("access-control-allow-origin: https://good.example"),
            "{good}"
        );
        let evil = raw_http(addr, &preflight("https://evil.example")).await;
        assert!(!evil.contains("access-control-allow-origin"), "{evil}");

        let ws_with_origin = |origin: &str| {
            let mut req = format!("ws://{addr}/ws").into_client_request().unwrap();
            req.headers_mut().insert("Origin", origin.parse().unwrap());
            req
        };
        assert!(
            connect_async(ws_with_origin("https://good.example"))
                .await
                .is_ok()
        );
        let err = connect_async(ws_with_origin("https://evil.example"))
            .await
            .expect_err("evil origin must be refused");
        assert!(err.to_string().contains("403"), "{err}");
    }

    /// Two players joined to a fresh room created with `settings`; match started.
    async fn started_room(
        server: &TestServer,
        settings: serde_json::Value,
    ) -> (String, WsClient, WsClient, String) {
        let room_id = server
            .manager
            .create_room("mock_game", Some(settings))
            .await
            .unwrap()
            .room_id;
        let mut ws1 = join_ws(server.addr, &room_id, None, None).await;
        let ServerMessage::Joined {
            player_token: token1,
            ..
        } = recv_msg(&mut ws1).await
        else {
            panic!("expected Joined");
        };
        let mut ws2 = join_ws(server.addr, &room_id, None, None).await;
        let _ = recv_msg(&mut ws2).await; // Joined
        let _ = expect_roster(&mut ws1).await;
        send_msg(&mut ws1, &ClientMessage::StartGame).await;
        let _ = expect_view(&mut ws1).await;
        let _ = expect_view(&mut ws2).await;
        (room_id, ws1, ws2, token1)
    }

    #[tokio::test]
    async fn room_settings_are_validated_defaulted_and_shared() {
        let server = spawn_test_server(RoomConfig::default()).await;

        let (status, body) = http_request(server.addr, "GET", "/games", None).await;
        assert_eq!(status, 200);
        let games: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            games["games"][0]["default_settings"],
            json!({ "turn_millis": null, "stall": false })
        );

        let bad = json!({ "game_id": "mock_game", "settings": { "turn_millis": 5 } }).to_string();
        let (status, body) = http_request(server.addr, "POST", "/rooms", Some(&bad)).await;
        assert_eq!(status, 400);
        assert!(body.contains("turn_millis must be at least 20"), "{body}");

        let unknown = json!({ "game_id": "mock_game", "settings": { "speed": 1 } }).to_string();
        let (status, body) = http_request(server.addr, "POST", "/rooms", Some(&unknown)).await;
        assert_eq!(status, 400);
        assert!(body.contains("invalid settings"), "{body}");

        let good =
            json!({ "game_id": "mock_game", "settings": { "turn_millis": 500 } }).to_string();
        let (status, body) = http_request(server.addr, "POST", "/rooms", Some(&good)).await;
        assert_eq!(status, 201);
        let created: serde_json::Value = serde_json::from_str(&body).unwrap();
        let canonical = json!({ "turn_millis": 500, "stall": false });
        assert_eq!(created["settings"], canonical);

        let room_id = created["room_id"].as_str().unwrap();
        let mut ws = join_ws(server.addr, room_id, None, None).await;
        match recv_msg(&mut ws).await {
            ServerMessage::Joined {
                game_id, settings, ..
            } => {
                assert_eq!(game_id, "mock_game");
                assert_eq!(settings, canonical);
            }
            other => panic!("expected Joined, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn game_deadline_fires_and_views_carry_server_time() {
        let server = spawn_test_server(RoomConfig::default()).await;
        let (_, mut ws1, mut ws2, _) = started_room(&server, json!({ "turn_millis": 150 })).await;

        // Nobody moves: the timer passes p1's turn to p2.
        let before = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        match recv_msg(&mut ws1).await {
            ServerMessage::StateUpdate { view, server_time } => {
                let view: MockView = serde_json::from_value(view).unwrap();
                assert_eq!(view.timeouts, 1);
                assert_eq!(view.current_turn, "p2");
                assert!(u128::from(server_time.as_millis()) >= before);
            }
            other => panic!("expected StateUpdate, got {other:?}"),
        }
        assert_eq!(expect_view(&mut ws2).await.timeouts, 1);

        // A move restarts the timer from the time of the move.
        send_msg(
            &mut ws2,
            &ClientMessage::Action {
                payload: json!({ "kind": "Play", "value": 2 }),
            },
        )
        .await;
        let view = expect_view(&mut ws2).await;
        assert_eq!((view.move_count, view.timeouts), (1, 1));
        assert_eq!(expect_view(&mut ws2).await.timeouts, 2);
    }

    #[tokio::test]
    async fn overdue_deadlines_catch_up_after_eviction() {
        let config = RoomConfig {
            idle_timeout: Duration::from_secs(60),
            empty_eviction_delay: Duration::from_millis(30),
            finished_eviction_delay: Duration::from_secs(60),
        };
        let server = spawn_test_server(config).await;
        let (room_id, ws1, ws2, token1) =
            started_room(&server, json!({ "turn_millis": 100 })).await;
        drop(ws1);
        drop(ws2);

        tokio::time::timeout(Duration::from_secs(2), async {
            while server.manager.is_room_in_memory(&room_id) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("room was not evicted");
        let evicted_view = {
            let snapshot = Storage::connect(&format!(
                "sqlite://{}",
                server._temp_dir.path().join("test.db").display()
            ))
            .await
            .unwrap()
            .load_room(&room_id)
            .await
            .unwrap()
            .unwrap();
            snapshot.state_json.unwrap()["timeouts"].as_u64().unwrap()
        };
        tokio::time::sleep(Duration::from_millis(450)).await;

        // Reloading fires every timer that came due while nobody was connected.
        let mut ws1 = join_ws(server.addr, &room_id, None, Some(token1)).await;
        let _ = recv_msg(&mut ws1).await; // Joined
        let caught_up = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let view = expect_view(&mut ws1).await;
                if u64::from(view.timeouts) >= evicted_view + 4 {
                    return view;
                }
            }
        })
        .await
        .expect("overdue deadlines did not fire after reload");
        assert!(caught_up.move_count == 0);
    }

    #[tokio::test]
    async fn a_deadline_the_game_never_advances_is_ignored() {
        let server = spawn_test_server(RoomConfig::default()).await;
        let (_, mut ws1, _ws2, _) =
            started_room(&server, json!({ "turn_millis": 30, "stall": true })).await;

        // One broadcast for the fired (but unchanged) deadline, then silence.
        let _ = expect_view(&mut ws1).await;
        let quiet = tokio::time::timeout(Duration::from_millis(300), ws1.next()).await;
        assert!(
            quiet.is_err(),
            "room kept firing a stalled deadline: {quiet:?}"
        );

        send_msg(
            &mut ws1,
            &ClientMessage::Action {
                payload: json!({ "kind": "Play", "value": 3 }),
            },
        )
        .await;
        assert_eq!(expect_view(&mut ws1).await.move_count, 1);
    }

    #[tokio::test]
    async fn static_mounts_serve_directories_and_files() {
        let site = TempDir::new().unwrap();
        std::fs::write(site.path().join("index.html"), "<h1>game</h1>").unwrap();
        std::fs::write(site.path().join("app.js"), "export {};").unwrap();
        let lib = site.path().join("lib.js");
        std::fs::write(&lib, "export const lib = 1;").unwrap();
        let dir = site.path().to_path_buf();

        let server = spawn_test_server_with(RoomConfig::default(), move |state| {
            state
                .with_static("/game", dir)
                .with_static("/client/lib.js", lib)
        })
        .await;

        let raw = raw_http(
            server.addr,
            &format!(
                "GET /game HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                server.addr
            ),
        )
        .await;
        assert!(raw.starts_with("http/1.1 308"), "{raw}");
        assert!(raw.contains("location: /game/"), "{raw}");

        let (status, body) = http_request(server.addr, "GET", "/game/", None).await;
        assert_eq!((status, body.as_str()), (200, "<h1>game</h1>"));
        let (status, _) = http_request(server.addr, "GET", "/game/app.js", None).await;
        assert_eq!(status, 200);
        let (status, body) = http_request(server.addr, "GET", "/client/lib.js", None).await;
        assert_eq!((status, body.as_str()), (200, "export const lib = 1;"));
        let (status, _) = http_request(server.addr, "GET", "/game/missing.js", None).await;
        assert_eq!(status, 404);
    }
}
