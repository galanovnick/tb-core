//! Tic-tac-toe for turn-core.
//!
//! Two players take turns marking a 3x3 board; three in a row wins and a full
//! board is a draw. Rooms may set a per-turn time limit: a player who runs out
//! of time loses.
//!
//! Wire format:
//! - Settings: `{ "turn_seconds": 30 }` (omit or `null` for no timer).
//! - Action: `{ "cell": 4 }`, cells numbered 0-8 row by row.
//! - View: see [`TicTacToeView`].

use std::{ops::RangeInclusive, time::Duration};

use serde::{Deserialize, Serialize};
use turn_core::{Game, GameOutcome, Timestamp};

/// Allowed per-turn time limits, in seconds.
pub const TURN_SECONDS_RANGE: RangeInclusive<u32> = 5..=600;

const LINES: [[usize; 3]; 8] = [
    [0, 1, 2],
    [3, 4, 5],
    [6, 7, 8],
    [0, 3, 6],
    [1, 4, 7],
    [2, 5, 8],
    [0, 4, 8],
    [2, 4, 6],
];

/// The game type registered with the server.
#[derive(Debug, Clone, Copy)]
pub struct TicTacToe;

/// Room options chosen at creation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TicTacToeSettings {
    /// Seconds each player has per move; `None` means no limit.
    pub turn_seconds: Option<u32>,
}

/// A player's symbol on the board.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mark {
    /// Moves first.
    X,
    /// Moves second.
    O,
}

/// How the match ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Finish {
    /// `winner` completed `line`.
    Line {
        /// Seat ID of the winner.
        winner: String,
        /// The three winning cells.
        line: [usize; 3],
    },
    /// The board filled up with no line.
    Draw,
    /// `loser` ran out of time.
    Timeout {
        /// Seat ID of the player who timed out.
        loser: String,
    },
}

/// Authoritative match state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TicTacToeState {
    /// Seat IDs, indexed so that `players[0]` plays X.
    players: [String; 2],
    board: [Option<Mark>; 9],
    /// Index into `players` of whoever moves next.
    turn: usize,
    turn_seconds: Option<u32>,
    turn_deadline: Option<Timestamp>,
    finish: Option<Finish>,
}

impl TicTacToeState {
    fn current_player(&self) -> &str {
        &self.players[self.turn]
    }

    fn mark_of(&self, player_id: &str) -> Option<Mark> {
        match self.players.iter().position(|p| p == player_id) {
            Some(0) => Some(Mark::X),
            Some(_) => Some(Mark::O),
            None => None,
        }
    }

    fn deadline_from(&self, now: Timestamp) -> Option<Timestamp> {
        self.turn_seconds
            .map(|secs| now.saturating_add(Duration::from_secs(u64::from(secs))))
    }
}

/// A cell to mark.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TicTacToeAction {
    /// Cell index 0-8, row by row from the top left.
    pub cell: usize,
}

/// What each player sees (tic-tac-toe has no hidden information).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicTacToeView {
    /// Cells 0-8, row by row.
    pub board: [Option<Mark>; 9],
    /// Seat playing X.
    pub x_player: String,
    /// Seat playing O.
    pub o_player: String,
    /// The viewer's mark (`None` for a non-player).
    pub your_mark: Option<Mark>,
    /// Seat that moves next.
    pub current_turn: String,
    /// Whether the viewer moves next (always `false` once finished).
    pub your_turn: bool,
    /// When the current turn times out, if the room has a timer.
    pub turn_deadline: Option<Timestamp>,
    /// Set once the match is over.
    pub finish: Option<Finish>,
}

impl Game for TicTacToe {
    type Settings = TicTacToeSettings;
    type State = TicTacToeState;
    type Action = TicTacToeAction;
    type View = TicTacToeView;

    fn id() -> &'static str {
        "tictactoe"
    }

    fn min_players() -> usize {
        2
    }

    fn max_players() -> usize {
        2
    }

    fn validate_settings(settings: &Self::Settings) -> Result<(), String> {
        match settings.turn_seconds {
            Some(secs) if !TURN_SECONDS_RANGE.contains(&secs) => Err(format!(
                "turn_seconds must be between {} and {}",
                TURN_SECONDS_RANGE.start(),
                TURN_SECONDS_RANGE.end()
            )),
            _ => Ok(()),
        }
    }

    fn initial_state(
        players: &[String],
        settings: &Self::Settings,
        seed: u64,
        now: Timestamp,
    ) -> Self::State {
        // The server always seats exactly `max_players() == 2` before starting.
        let (first, second) = (players[0].clone(), players[1].clone());
        // The seed picks who plays X (and so moves first).
        let players = if seed.is_multiple_of(2) {
            [first, second]
        } else {
            [second, first]
        };
        let mut state = TicTacToeState {
            players,
            board: [None; 9],
            turn: 0,
            turn_seconds: settings.turn_seconds,
            turn_deadline: None,
            finish: None,
        };
        state.turn_deadline = state.deadline_from(now);
        state
    }

    fn validate(state: &Self::State, player_id: &str, action: &Self::Action) -> Result<(), String> {
        if state.finish.is_some() {
            return Err("The game is over".to_string());
        }
        if state.current_player() != player_id {
            return Err("Not your turn".to_string());
        }
        match state.board.get(action.cell) {
            None => Err("Cell must be between 0 and 8".to_string()),
            Some(Some(_)) => Err("That cell is taken".to_string()),
            Some(None) => Ok(()),
        }
    }

    fn apply(state: &mut Self::State, player_id: &str, action: Self::Action, now: Timestamp) {
        let mark = if state.turn == 0 { Mark::X } else { Mark::O };
        state.board[action.cell] = Some(mark);

        let winning_line = LINES
            .iter()
            .find(|line| line.iter().all(|&cell| state.board[cell] == Some(mark)));
        if let Some(&line) = winning_line {
            state.finish = Some(Finish::Line {
                winner: player_id.to_string(),
                line,
            });
            state.turn_deadline = None;
        } else if state.board.iter().all(Option::is_some) {
            state.finish = Some(Finish::Draw);
            state.turn_deadline = None;
        } else {
            state.turn = 1 - state.turn;
            state.turn_deadline = state.deadline_from(now);
        }
    }

    fn player_view(state: &Self::State, player_id: &str) -> Self::View {
        TicTacToeView {
            board: state.board,
            x_player: state.players[0].clone(),
            o_player: state.players[1].clone(),
            your_mark: state.mark_of(player_id),
            current_turn: state.current_player().to_string(),
            your_turn: state.finish.is_none() && state.current_player() == player_id,
            turn_deadline: state.turn_deadline,
            finish: state.finish.clone(),
        }
    }

    fn outcome(state: &Self::State) -> Option<GameOutcome> {
        match state.finish.as_ref()? {
            Finish::Line { winner, .. } => Some(GameOutcome::Winner(winner.clone())),
            Finish::Draw => Some(GameOutcome::Draw),
            Finish::Timeout { loser } => {
                let winner = state.players.iter().find(|p| *p != loser)?;
                Some(GameOutcome::Winner(winner.clone()))
            }
        }
    }

    fn deadline(state: &Self::State) -> Option<Timestamp> {
        state.turn_deadline
    }

    fn on_deadline(state: &mut Self::State, _due: Timestamp) {
        state.finish = Some(Finish::Timeout {
            loser: state.current_player().to_string(),
        });
        state.turn_deadline = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: Timestamp = Timestamp::from_millis(1_000_000);

    fn players() -> Vec<String> {
        vec!["p1".to_string(), "p2".to_string()]
    }

    /// p1 plays X when the seed is even.
    fn new_game(turn_seconds: Option<u32>) -> TicTacToeState {
        TicTacToe::initial_state(&players(), &TicTacToeSettings { turn_seconds }, 0, T0)
    }

    fn play(state: &mut TicTacToeState, player: &str, cell: usize) {
        let action = TicTacToeAction { cell };
        TicTacToe::validate(state, player, &action).expect("move should be legal");
        TicTacToe::apply(state, player, action, T0);
    }

    #[test]
    fn seed_picks_who_plays_x() {
        let even = TicTacToe::initial_state(&players(), &TicTacToeSettings::default(), 2, T0);
        let odd = TicTacToe::initial_state(&players(), &TicTacToeSettings::default(), 3, T0);
        assert_eq!(TicTacToe::player_view(&even, "p1").your_mark, Some(Mark::X));
        assert_eq!(TicTacToe::player_view(&odd, "p1").your_mark, Some(Mark::O));
        assert_eq!(odd.current_player(), "p2");
    }

    #[test]
    fn three_in_a_row_wins() {
        let mut state = new_game(None);
        for (player, cell) in [("p1", 0), ("p2", 3), ("p1", 1), ("p2", 4)] {
            play(&mut state, player, cell);
            assert_eq!(TicTacToe::outcome(&state), None);
        }
        play(&mut state, "p1", 2);
        assert_eq!(
            TicTacToe::outcome(&state),
            Some(GameOutcome::Winner("p1".into()))
        );
        let view = TicTacToe::player_view(&state, "p2");
        assert_eq!(
            view.finish,
            Some(Finish::Line {
                winner: "p1".into(),
                line: [0, 1, 2]
            })
        );
        assert!(!view.your_turn);
    }

    #[test]
    fn full_board_without_line_is_draw() {
        let mut state = new_game(None);
        // X O X / X O O / O X X
        for (player, cell) in [
            ("p1", 0),
            ("p2", 1),
            ("p1", 2),
            ("p2", 4),
            ("p1", 3),
            ("p2", 5),
            ("p1", 7),
            ("p2", 6),
            ("p1", 8),
        ] {
            play(&mut state, player, cell);
        }
        assert_eq!(TicTacToe::outcome(&state), Some(GameOutcome::Draw));
    }

    #[test]
    fn illegal_moves_are_rejected() {
        let mut state = new_game(None);
        let at = |cell| TicTacToeAction { cell };
        assert_eq!(
            TicTacToe::validate(&state, "p2", &at(0)),
            Err("Not your turn".into())
        );
        assert_eq!(
            TicTacToe::validate(&state, "p1", &at(9)),
            Err("Cell must be between 0 and 8".into())
        );
        play(&mut state, "p1", 4);
        assert_eq!(
            TicTacToe::validate(&state, "p2", &at(4)),
            Err("That cell is taken".into())
        );
    }

    #[test]
    fn settings_are_validated() {
        let with = |turn_seconds| TicTacToeSettings { turn_seconds };
        assert!(TicTacToe::validate_settings(&with(None)).is_ok());
        assert!(TicTacToe::validate_settings(&with(Some(30))).is_ok());
        assert!(TicTacToe::validate_settings(&with(Some(4))).is_err());
        assert!(TicTacToe::validate_settings(&with(Some(601))).is_err());
        let parsed: TicTacToeSettings =
            serde_json::from_str(r#"{"turn_seconds":10}"#).expect("valid settings JSON");
        assert_eq!(parsed, with(Some(10)));
        assert!(serde_json::from_str::<TicTacToeSettings>(r#"{"board":4}"#).is_err());
    }

    #[test]
    fn turn_timer_restarts_each_move_and_timeout_loses() {
        let mut state = new_game(Some(10));
        assert_eq!(
            TicTacToe::deadline(&state),
            Some(Timestamp::from_millis(1_010_000))
        );

        let later = Timestamp::from_millis(1_004_000);
        TicTacToe::apply(&mut state, "p1", TicTacToeAction { cell: 0 }, later);
        let due = Timestamp::from_millis(1_014_000);
        assert_eq!(TicTacToe::deadline(&state), Some(due));

        TicTacToe::on_deadline(&mut state, due);
        assert_eq!(TicTacToe::deadline(&state), None);
        assert_eq!(
            TicTacToe::outcome(&state),
            Some(GameOutcome::Winner("p1".into()))
        );
        assert_eq!(
            TicTacToe::player_view(&state, "p1").finish,
            Some(Finish::Timeout { loser: "p2".into() })
        );
    }

    #[test]
    fn no_timer_means_no_deadline() {
        assert_eq!(TicTacToe::deadline(&new_game(None)), None);
    }
}
