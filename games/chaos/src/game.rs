//! The turn-core [`Game`] implementation: room settings, per-player views,
//! the turn timer, forfeits and the final ranking.
//!
//! Wire format:
//! - Settings: `{ "language": "ru", "target": null, "turn_seconds": 60 }`.
//!   Every field is optional. A missing `target` uses 30 points for 3-4 players
//!   and 25 for 5-6. `"turn_seconds": null` turns the timer off.
//! - Action: a [`Move`], such as `{"type": "place", "card": 2, "pos": 0}`.
//! - View: see [`ChaosView`].

use std::{ops::RangeInclusive, time::Duration};

use rand::{SeedableRng, seq::SliceRandom};
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};
use turn_core::{Game, GameOutcome, Standing, Timestamp};

use crate::{
    cards::Card,
    chain::to_word,
    pack::{DEFAULT_LANGUAGE, LanguagePack, language_pack},
    rules::{Event, Move, Phase, Rules, gridlock_passes},
};

/// Allowed per-turn time limits, in seconds.
pub const TURN_SECONDS_RANGE: RangeInclusive<u32> = 10..=600;
/// The turn timer a room gets when its settings do not mention one.
pub const DEFAULT_TURN_SECONDS: u32 = 60;
/// Allowed target scores.
pub const TARGET_RANGE: RangeInclusive<i32> = 5..=200;

/// The game type registered with the server.
#[derive(Debug, Clone, Copy)]
pub struct WordChaos;

/// Room options chosen at creation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ChaosSettings {
    /// Id of an installed language pack.
    pub language: String,
    /// Score that ends the game; `None` picks it from the player count.
    pub target: Option<i32>,
    /// Seconds per turn step; `None` means no limit.
    pub turn_seconds: Option<u32>,
}

impl Default for ChaosSettings {
    fn default() -> Self {
        Self {
            language: DEFAULT_LANGUAGE.to_string(),
            target: None,
            turn_seconds: Some(DEFAULT_TURN_SECONDS),
        }
    }
}

/// Authoritative match state, persisted by the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChaosState {
    language: String,
    /// Seat ids in turn order; index `i` is player `i` in [`Rules`].
    players: Vec<String>,
    rules: Rules,
    turn_seconds: Option<u32>,
    turn_deadline: Option<Timestamp>,
}

impl ChaosState {
    fn pack(&self) -> Option<&'static LanguagePack> {
        language_pack(&self.language)
    }

    fn index_of(&self, player_id: &str) -> Option<usize> {
        self.players.iter().position(|p| p == player_id)
    }

    /// Restart the timer for whoever acts next, or stop it once the game is
    /// over.
    fn restart_timer(&mut self, now: Timestamp) {
        self.turn_deadline = match self.turn_seconds {
            Some(secs) if !self.rules.is_finished() => {
                Some(now.saturating_add(Duration::from_secs(u64::from(secs))))
            }
            _ => None,
        };
    }
}

/// One player as everyone sees them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlayerSummary {
    /// Seat id (`"p1"`, ...).
    pub id: String,
    /// Current score.
    pub score: i32,
    /// Cards in hand (the cards themselves stay hidden).
    pub hand_size: usize,
    /// `false` once the player has left.
    pub active: bool,
}

/// One letter of the alphabet, for the WILD letter picker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LetterInfo {
    /// The letter.
    pub letter: char,
    /// Cards of this letter in the full deck (0: playable only with a WILD).
    pub cards: u32,
    /// Whether it scores a bonus point in a claimed word.
    pub bonus: bool,
}

/// What one player sees. Player numbers in `phase`, `log`, `current` and `you`
/// are indices into `players`, which is in turn order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChaosView {
    /// Language pack id.
    pub language: String,
    /// Language pack name, shown to players.
    pub language_name: String,
    /// Shortest word that can be claimed.
    pub min_word_len: usize,
    /// The alphabet.
    pub letters: Vec<LetterInfo>,
    /// Everyone, in turn order.
    pub players: Vec<PlayerSummary>,
    /// The viewer's number, or `None` for someone not in the game.
    pub you: Option<usize>,
    /// The viewer's own cards; card fields in actions index this list.
    pub hand: Vec<Card>,
    /// The Chain.
    pub chain: String,
    /// Tokens in the Pot.
    pub pot: u32,
    /// Score that ends the game.
    pub target: i32,
    /// Cards left in the draw pile.
    pub deck_size: usize,
    /// Cards in the discard pile.
    pub discarded: u32,
    /// The current step (claim prompt points, Prove It's prover, ...).
    pub phase: Phase,
    /// Whose turn it is in the rotation.
    pub current: usize,
    /// Who must act now; `None` once the game is over.
    pub acting: Option<usize>,
    /// Whether the viewer must act now.
    pub your_turn: bool,
    /// Passes in a row on the current Chain.
    pub passes_in_row: usize,
    /// Passes in a row that cause Gridlock.
    pub gridlock_passes: usize,
    /// Turns left once the draw pile is empty.
    pub final_turns_left: Option<usize>,
    /// When the acting player runs out of time, if the room has a timer.
    pub turn_deadline: Option<Timestamp>,
    /// Recent events, oldest first.
    pub log: Vec<Event>,
}

impl Game for WordChaos {
    type Settings = ChaosSettings;
    type State = ChaosState;
    type Action = Move;
    type View = ChaosView;

    fn id() -> &'static str {
        "chaos"
    }

    fn min_players() -> usize {
        3
    }

    fn max_players() -> usize {
        6
    }

    fn validate_settings(settings: &Self::Settings) -> Result<(), String> {
        if language_pack(&settings.language).is_none() {
            return Err(format!("Unknown language {:?}", settings.language));
        }
        if let Some(target) = settings.target
            && !TARGET_RANGE.contains(&target)
        {
            return Err(format!(
                "target must be between {} and {}",
                TARGET_RANGE.start(),
                TARGET_RANGE.end()
            ));
        }
        if let Some(secs) = settings.turn_seconds
            && !TURN_SECONDS_RANGE.contains(&secs)
        {
            return Err(format!(
                "turn_seconds must be between {} and {}",
                TURN_SECONDS_RANGE.start(),
                TURN_SECONDS_RANGE.end()
            ));
        }
        Ok(())
    }

    fn initial_state(
        players: &[String],
        settings: &Self::Settings,
        seed: u64,
        now: Timestamp,
    ) -> Self::State {
        // The server ran `validate_settings` when the room was created, and
        // packs are installed at startup and never removed.
        let pack = language_pack(&settings.language)
            .expect("the room's language pack was checked when the room was created");
        // Random seating (rule 2.2), from a different stream than the deck.
        let mut order = players.to_vec();
        order.shuffle(&mut ChaCha8Rng::seed_from_u64(seed.wrapping_add(1)));
        let mut state = ChaosState {
            language: settings.language.clone(),
            rules: Rules::new(pack, order.len(), settings.target, seed),
            players: order,
            turn_seconds: settings.turn_seconds,
            turn_deadline: None,
        };
        state.restart_timer(now);
        state
    }

    fn validate(state: &Self::State, player_id: &str, action: &Self::Action) -> Result<(), String> {
        let pack = state
            .pack()
            .ok_or("This game's language pack is not installed")?;
        let player = state
            .index_of(player_id)
            .ok_or("You are not in this game")?;
        state
            .rules
            .validate(pack, player, action)
            .map_err(|err| err.to_string())
    }

    fn apply(state: &mut Self::State, player_id: &str, action: Self::Action, now: Timestamp) {
        let (Some(pack), Some(player)) = (state.pack(), state.index_of(player_id)) else {
            return;
        };
        // The server calls `apply` only after `validate` accepted the action.
        if state.rules.apply(pack, player, action).is_ok() {
            state.restart_timer(now);
        }
    }

    fn player_view(state: &Self::State, player_id: &str) -> Self::View {
        let rules = &state.rules;
        let you = state.index_of(player_id);
        let pack = state.pack();
        let letters = pack.map_or_else(Vec::new, |pack| {
            pack.letter_counts()
                .map(|(letter, cards)| LetterInfo {
                    letter,
                    cards,
                    bonus: pack.is_bonus(letter),
                })
                .collect()
        });
        let players = state
            .players
            .iter()
            .enumerate()
            .map(|(index, id)| PlayerSummary {
                id: id.clone(),
                score: rules.scores()[index],
                hand_size: rules.hand(index).len(),
                active: rules.is_active(index),
            })
            .collect();
        let active_players = (0..rules.players()).filter(|&p| rules.is_active(p)).count();
        ChaosView {
            language: state.language.clone(),
            language_name: pack.map_or_else(String::new, |pack| pack.name().to_string()),
            min_word_len: pack.map_or(0, LanguagePack::min_word_len),
            letters,
            players,
            you,
            hand: you.map_or_else(Vec::new, |p| rules.hand(p).to_vec()),
            chain: to_word(rules.chain()),
            pot: rules.pot(),
            target: rules.target(),
            deck_size: rules.deck_len(),
            discarded: rules.discarded(),
            phase: rules.phase().clone(),
            current: rules.current(),
            acting: rules.acting_player(),
            your_turn: you.is_some() && rules.acting_player() == you,
            passes_in_row: rules.passes_in_row(),
            gridlock_passes: gridlock_passes(active_players),
            final_turns_left: rules.final_turns_left(),
            turn_deadline: state.turn_deadline,
            log: rules.log().to_vec(),
        }
    }

    fn outcome(state: &Self::State) -> Option<GameOutcome> {
        if !state.rules.is_finished() {
            return None;
        }
        Some(GameOutcome::Ranked(standings(state)))
    }

    fn forfeit(state: &mut Self::State, player_id: &str, now: Timestamp) {
        let Some(player) = state.index_of(player_id) else {
            return;
        };
        let acting_before = state.rules.acting_player();
        state.rules.forfeit(player);
        if state.rules.acting_player() != acting_before || state.rules.is_finished() {
            state.restart_timer(now);
        }
    }

    fn deadline(state: &Self::State) -> Option<Timestamp> {
        state.turn_deadline
    }

    fn on_deadline(state: &mut Self::State, due: Timestamp) {
        match state.pack() {
            Some(pack) => {
                state.rules.timeout(pack);
                state.restart_timer(due);
            }
            // Without its pack the game can't continue; stop the timer so
            // the server does not keep firing it.
            None => state.turn_deadline = None,
        }
    }
}

/// Final placements: players still in the game by score, then those who
/// left, by score. Equal players share a rank (1, 1, 3, ...).
fn standings(state: &ChaosState) -> Vec<Standing> {
    let rules = &state.rules;
    let mut order: Vec<usize> = (0..state.players.len()).collect();
    let key = |p: usize| (rules.is_active(p), rules.scores()[p]);
    // `Reverse` sorts best first; the sort is stable, so ties keep turn order.
    order.sort_by_key(|&p| std::cmp::Reverse(key(p)));
    let mut standings: Vec<Standing> = Vec::with_capacity(order.len());
    for (place, &p) in order.iter().enumerate() {
        let tied = place > 0 && key(order[place - 1]) == key(p);
        let rank = match standings.last() {
            Some(previous) if tied => previous.rank,
            _ => u32::try_from(place + 1).unwrap_or(u32::MAX),
        };
        standings.push(Standing {
            player_id: state.players[p].clone(),
            rank,
            score: Some(i64::from(rules.scores()[p])),
        });
    }
    standings
}

#[cfg(test)]
mod tests;
