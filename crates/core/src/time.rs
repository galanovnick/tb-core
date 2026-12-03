//! Wall-clock timestamps used for game deadlines (turn timers, chess clocks).

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// A point in time, in milliseconds since the Unix epoch.
///
/// The server supplies the current time to [`crate::Game`] methods, so games
/// stay pure and deterministic: they never read the clock themselves. Store
/// deadlines in your game state as `Timestamp`s; they survive server restarts
/// because they are absolute.
///
/// Serializes as a plain integer, so clients can compare it with the
/// `server_time` sent alongside every view.
///
/// # Examples
/// ```
/// use std::time::Duration;
/// use turn_core::Timestamp;
///
/// let start = Timestamp::from_millis(1_000);
/// let deadline = start.saturating_add(Duration::from_secs(30));
/// assert_eq!(deadline.as_millis(), 31_000);
/// assert!(deadline > start);
/// assert_eq!(serde_json::to_string(&deadline).expect("u64 serializes"), "31000");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Timestamp(u64);

impl Timestamp {
    /// Build a timestamp from milliseconds since the Unix epoch.
    #[must_use]
    pub const fn from_millis(millis: u64) -> Self {
        Self(millis)
    }

    /// Milliseconds since the Unix epoch.
    #[must_use]
    pub const fn as_millis(self) -> u64 {
        self.0
    }

    /// This timestamp moved forward by `duration`, clamped at the maximum value.
    #[must_use]
    pub fn saturating_add(self, duration: Duration) -> Self {
        let millis = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
        Self(self.0.saturating_add(millis))
    }

    /// Time from `earlier` to `self`, or zero if `earlier` is later.
    #[must_use]
    pub const fn saturating_duration_since(self, earlier: Self) -> Duration {
        Duration::from_millis(self.0.saturating_sub(earlier.0))
    }
}
