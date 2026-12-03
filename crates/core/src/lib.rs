//! Pure traits and wire protocol types for turn-based games.
//!
//! This crate contains no networking or I/O dependencies so that concrete
//! game implementations can be unit-tested in milliseconds.

pub mod game;
pub mod protocol;
pub mod time;

pub use game::{Game, GameOutcome, Standing};
pub use protocol::{ClientMessage, PlayerInfo, ServerMessage};
pub use time::Timestamp;
