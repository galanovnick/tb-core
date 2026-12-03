//! The Word Chaos rules as a pure state machine (concept sections 2-4, plus
//! the defaults listed in `word_chaos_plan.MD`, section 2).
//!
//! Players are numbered `0..n` in turn order. [`Rules`] knows nothing about
//! seats, timers or the network: the `Game` implementation maps seat ids to
//! these numbers and calls [`Rules::timeout`] when a turn runs out.
//!
//! A turn has up to two steps:
//! 1. **Move** (`Phase::Move`): place a letter, play an action card, or pass.
//! 2. **Claim prompt** (`Phase::ClaimPrompt`): only if the move left a valid
//!    word; the player claims it or leaves it.
//!
//! Gridlock interrupts the rotation with `Phase::ProveIt`, where only the last
//! player who changed the Chain may act.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    cards::{Card, shuffled_deck},
    chain::{reachable_by_inserting, to_word},
    pack::LanguagePack,
};

/// Cards in a full hand.
pub const HAND_SIZE: usize = 7;
/// The Pot never holds more tokens than this (rule 4.2).
pub const POT_CAP: u32 = 10;
/// Gridlock never needs more passes in a row than this (rule 4.3).
pub const MAX_GRIDLOCK_PASSES: usize = 3;
/// Points won or lost by Prove It (rule 4.3).
pub const PROVE_IT_POINTS: i32 = 2;
/// Most cards a pass may discard (rule 2.3).
pub const MAX_PASS_DISCARDS: usize = 2;
/// Events kept in [`Rules::log`]; older ones are dropped.
pub const LOG_LIMIT: usize = 30;

/// The default target score: 30 with 3-4 players, 25 with 5-6 (rule 4.5).
pub fn default_target(players: usize) -> i32 {
    if players <= 4 { 30 } else { 25 }
}

/// Passes in a row that cause Gridlock with `active` players still in the
/// game: everyone but the last player to change the Chain, at most 3.
///
/// # Examples
/// ```
/// # use turn_game_chaos::rules::gridlock_passes;
/// assert_eq!([3, 4, 5, 6].map(gridlock_passes), [2, 3, 3, 3]);
/// ```
pub fn gridlock_passes(active: usize) -> usize {
    active.saturating_sub(1).clamp(1, MAX_GRIDLOCK_PASSES)
}

/// A letter taken from the hand: a letter card, or a WILD with the letter it
/// stands for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LetterPlay {
    /// Index of the card in the player's hand.
    pub card: usize,
    /// The letter a WILD stands for (any case; folded by the pack). Ignored
    /// for letter cards.
    #[serde(default)]
    pub letter: Option<char>,
}

/// A letter from the hand and where it goes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Placement {
    /// Index of the card in the player's hand.
    pub card: usize,
    /// The letter a WILD stands for; ignored for letter cards.
    #[serde(default)]
    pub letter: Option<char>,
    /// Insert before the letter at this index; the Chain's length means "at
    /// the end".
    pub pos: usize,
}

/// Everything a player can do. Card fields are indices into the player's
/// hand as it is at the start of the move.
///
/// JSON uses a `type` tag: `{"type": "place", "card": 2, "pos": 0}`,
/// `{"type": "pass", "discard": [0, 5]}`, `{"type": "claim"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Move {
    /// Put one letter anywhere in the Chain.
    Place {
        /// Index of the letter card or WILD in the hand.
        card: usize,
        /// The letter a WILD stands for.
        #[serde(default)]
        letter: Option<char>,
        /// Insert before this index.
        pos: usize,
    },
    /// DOUBLE: place two letters. `second.pos` counts in the Chain after the
    /// first letter is in.
    Double {
        /// Index of the DOUBLE card.
        card: usize,
        /// Placed first.
        first: Placement,
        /// Placed second.
        second: Placement,
    },
    /// DELETE: remove the letter at `pos`. The Chain may not become empty.
    Delete {
        /// Index of the DELETE card.
        card: usize,
        /// Letter to remove.
        pos: usize,
    },
    /// REPLACE: put a letter from the hand in place of the letter at `pos`.
    Replace {
        /// Index of the REPLACE card.
        card: usize,
        /// Letter to replace.
        pos: usize,
        /// The new letter.
        with: LetterPlay,
    },
    /// SWAP: exchange the letters at `pos` and `pos + 1`.
    Swap {
        /// Index of the SWAP card.
        card: usize,
        /// Left letter of the pair.
        pos: usize,
    },
    /// Do nothing to the Chain; discard up to two cards.
    Pass {
        /// Hand indices to discard.
        #[serde(default)]
        discard: Vec<usize>,
    },
    /// At the claim prompt: score the word.
    Claim,
    /// At the claim prompt: leave the word for the next player.
    Leave,
    /// During Prove It: a word the Chain can still become.
    Prove {
        /// The word, in any case.
        word: String,
    },
    /// During Prove It: admit there is no word.
    GiveUp,
}

/// Which step the game is in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Phase {
    /// The current player chooses a move.
    Move,
    /// The current player made a word worth `points` and may claim it.
    ClaimPrompt {
        /// What claiming would score.
        points: i32,
    },
    /// Gridlock: `prover` must name a word the Chain can become.
    ProveIt {
        /// The last player who changed the Chain.
        prover: usize,
    },
    /// The game is over.
    Finished,
}

/// How a move changed the Chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// One letter placed.
    Place,
    /// Two letters placed with DOUBLE.
    Double,
    /// One letter removed with DELETE.
    Delete,
    /// One letter replaced with REPLACE.
    Replace,
    /// Two letters swapped with SWAP.
    Swap,
}

/// Something that happened, for the move log shown to players.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    /// `player` changed the Chain, which is now `chain`.
    Changed {
        /// Who moved.
        player: usize,
        /// What they did.
        change: ChangeKind,
        /// The Chain after the move.
        chain: String,
    },
    /// `player` passed and discarded `discarded` cards.
    Passed {
        /// Who passed.
        player: usize,
        /// How many cards they discarded.
        discarded: usize,
    },
    /// `player` claimed `word` for `points`.
    Claimed {
        /// Who claimed.
        player: usize,
        /// The word.
        word: String,
        /// Points scored, Pot included.
        points: i32,
    },
    /// `player` made `word` and left it unclaimed.
    LeftWord {
        /// Who left it.
        player: usize,
        /// The word.
        word: String,
    },
    /// Everyone passed on `chain`; `prover` must Prove It.
    Gridlock {
        /// The last player who changed the Chain.
        prover: usize,
        /// The stuck Chain.
        chain: String,
    },
    /// `player` proved the Chain can become `word`.
    Proved {
        /// The prover.
        player: usize,
        /// Their word.
        word: String,
    },
    /// `player` could not prove `chain`.
    ProofFailed {
        /// The prover.
        player: usize,
        /// The stuck Chain.
        chain: String,
    },
    /// `chain` was cleared because the player who must prove it has left.
    ChainDropped {
        /// The cleared Chain.
        chain: String,
    },
    /// `player` left the game.
    Forfeited {
        /// Who left.
        player: usize,
    },
    /// The draw pile ran out: every player has one more turn.
    FinalRound,
}

/// Why a move was rejected. The message is shown to the player.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MoveError {
    /// The game has ended.
    #[error("The game is over")]
    GameOver,
    /// The player has left the game.
    #[error("You have left this game")]
    Forfeited,
    /// Someone else must act.
    #[error("Not your turn")]
    NotYourTurn,
    /// The move does not fit the current step (for example, `claim` during
    /// the move step).
    #[error("You can't do that now")]
    WrongPhase,
    /// A hand index is out of range.
    #[error("You don't have card {0}")]
    NoSuchCard(usize),
    /// The same hand card is used twice.
    #[error("Card {0} is used twice")]
    CardUsedTwice(usize),
    /// A letter was expected, but the card is an action card.
    #[error("Card {0} is not a letter or WILD")]
    NotALetter(usize),
    /// A specific action card was expected.
    #[error("Card {card} is not a {expected:?} card")]
    WrongCard {
        /// The hand index given.
        card: usize,
        /// The card it should be.
        expected: Card,
    },
    /// A WILD was played without naming a letter.
    #[error("Name the letter for your WILD")]
    WildNeedsLetter,
    /// A named letter is not in the pack's alphabet.
    #[error("{0:?} is not a letter of this game")]
    UnknownLetter(char),
    /// A Chain position is out of range.
    #[error("There is no position {0} in the Chain")]
    BadPosition(usize),
    /// DELETE would leave the Chain empty.
    #[error("DELETE can't remove the last letter")]
    WouldEmptyChain,
    /// The move leaves the Chain as it was.
    #[error("That move doesn't change the Chain")]
    NoChange,
    /// No-Undo rule (2.4).
    #[error("You can't undo the previous player's move")]
    Undo,
    /// A pass discards too many cards.
    #[error("You can discard at most {MAX_PASS_DISCARDS} cards")]
    TooManyDiscards,
    /// Prove It: the word is not in the word list.
    #[error("{0} is not in the word list")]
    NotAWord(String),
    /// Prove It: the word is not longer than the Chain.
    #[error("Your word must be longer than the Chain")]
    ProofTooShort,
    /// Prove It: the Chain can't become the word by inserting letters.
    #[error("The Chain can't become {0} by adding letters")]
    ProofUnreachable(String),
}

/// A validated change to the Chain, ready to apply.
struct Change {
    chain: Vec<char>,
    /// Hand indices the move uses up.
    used: Vec<usize>,
    /// Cards that go to the discard pile: action cards and removed letters.
    discarded: u32,
    kind: ChangeKind,
}

/// The whole game state. Serializable, so the server can persist it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rules {
    target: i32,
    hands: Vec<Vec<Card>>,
    active: Vec<bool>,
    scores: Vec<i32>,
    /// Draw pile; cards are drawn from the end.
    deck: Vec<Card>,
    /// Cards in the discard pile. Only the count matters: it is never reused.
    discarded: u32,
    chain: Vec<char>,
    pot: u32,
    /// Whose turn it is (their move step or claim prompt).
    current: usize,
    phase: Phase,
    /// The Chain at the start of the current turn.
    turn_start: Vec<char>,
    /// The Chain at the start of the previous turn, for No-Undo. `None` right
    /// after the Chain was cleared.
    prev_turn_start: Option<Vec<char>>,
    last_changer: Option<usize>,
    passes_in_row: usize,
    /// Set once the draw pile is empty: turns left before the game ends.
    final_turns_left: Option<usize>,
    log: Vec<Event>,
}

impl Rules {
    /// Shuffle the deck for `pack` with `seed` and deal a hand to each of
    /// `players` players. `target` defaults to [`default_target`].
    ///
    /// # Examples
    /// ```
    /// # use turn_game_chaos::{pack::LanguagePack, rules::{Phase, Rules}};
    /// # let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("packs/ru");
    /// # let pack = LanguagePack::load(&dir).expect("the shipped pack is valid");
    /// let rules = Rules::new(&pack, 3, None, 42);
    /// assert_eq!(rules.hand(0).len(), 7);
    /// assert_eq!(rules.deck_len(), 120 - 3 * 7);
    /// assert_eq!(rules.target(), 30);
    /// assert_eq!(rules.phase(), &Phase::Move);
    /// ```
    pub fn new(pack: &LanguagePack, players: usize, target: Option<i32>, seed: u64) -> Self {
        let mut deck = shuffled_deck(pack, seed);
        let hands = (0..players)
            .map(|_| {
                let keep = deck.len().saturating_sub(HAND_SIZE);
                deck.split_off(keep)
            })
            .collect();
        Self {
            target: target.unwrap_or_else(|| default_target(players)),
            hands,
            active: vec![true; players],
            scores: vec![0; players],
            deck,
            discarded: 0,
            chain: Vec::new(),
            pot: 0,
            current: 0,
            phase: Phase::Move,
            turn_start: Vec::new(),
            prev_turn_start: None,
            last_changer: None,
            passes_in_row: 0,
            final_turns_left: None,
            log: Vec::new(),
        }
    }

    /// Number of players, including those who left.
    pub fn players(&self) -> usize {
        self.hands.len()
    }

    /// The score that ends the game.
    pub fn target(&self) -> i32 {
        self.target
    }

    /// The current step.
    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    /// Whose turn it is in the rotation (during Prove It, the player after
    /// the last passer, who moves once Prove It is resolved).
    pub fn current(&self) -> usize {
        self.current
    }

    /// The player who must act now, or `None` once the game is over.
    pub fn acting_player(&self) -> Option<usize> {
        match self.phase {
            Phase::Move | Phase::ClaimPrompt { .. } => Some(self.current),
            Phase::ProveIt { prover } => Some(prover),
            Phase::Finished => None,
        }
    }

    /// The Chain, letter by letter.
    pub fn chain(&self) -> &[char] {
        &self.chain
    }

    /// Tokens in the Pot.
    pub fn pot(&self) -> u32 {
        self.pot
    }

    /// Scores by player.
    pub fn scores(&self) -> &[i32] {
        &self.scores
    }

    /// `player`'s hand (empty for an unknown player).
    pub fn hand(&self, player: usize) -> &[Card] {
        self.hands.get(player).map_or(&[], Vec::as_slice)
    }

    /// Whether `player` is still in the game.
    pub fn is_active(&self, player: usize) -> bool {
        self.active.get(player).copied().unwrap_or(false)
    }

    /// Cards left in the draw pile.
    pub fn deck_len(&self) -> usize {
        self.deck.len()
    }

    /// Cards in the discard pile.
    pub fn discarded(&self) -> u32 {
        self.discarded
    }

    /// Turns left once the draw pile is empty, `None` before that.
    pub fn final_turns_left(&self) -> Option<usize> {
        self.final_turns_left
    }

    /// Passes in a row since the Chain last changed.
    pub fn passes_in_row(&self) -> usize {
        self.passes_in_row
    }

    /// Recent events, oldest first, at most [`LOG_LIMIT`].
    pub fn log(&self) -> &[Event] {
        &self.log
    }

    /// Whether the game is over.
    pub fn is_finished(&self) -> bool {
        self.phase == Phase::Finished
    }

    /// Set a score directly, for tests elsewhere in the crate.
    #[cfg(test)]
    pub(crate) fn set_score(&mut self, player: usize, score: i32) {
        self.scores[player] = score;
    }

    /// Check whether `player` may make `mv` now, without changing anything.
    ///
    /// # Errors
    /// Returns the [`MoveError`] explaining why the move is not allowed.
    pub fn validate(&self, pack: &LanguagePack, player: usize, mv: &Move) -> Result<(), MoveError> {
        self.check_actor(player)?;
        match (&self.phase, mv) {
            (Phase::Move, Move::Pass { discard }) => self.check_pass(player, discard),
            (Phase::Move, Move::Claim | Move::Leave | Move::Prove { .. } | Move::GiveUp) => {
                Err(MoveError::WrongPhase)
            }
            (Phase::Move, _) => self.plan_change(pack, player, mv).map(|_| ()),
            (Phase::ClaimPrompt { .. }, Move::Claim | Move::Leave) => Ok(()),
            (Phase::ProveIt { .. }, Move::Prove { word }) => self.check_proof(pack, word),
            (Phase::ProveIt { .. }, Move::GiveUp) => Ok(()),
            (Phase::ClaimPrompt { .. } | Phase::ProveIt { .. }, _) => Err(MoveError::WrongPhase),
            (Phase::Finished, _) => Err(MoveError::GameOver),
        }
    }

    /// Validate and apply `mv` for `player`. Nothing changes if it is
    /// rejected.
    ///
    /// # Errors
    /// Returns the [`MoveError`] from [`Rules::validate`].
    ///
    /// # Examples
    /// ```
    /// # use turn_game_chaos::{pack::LanguagePack, rules::{Move, Rules}};
    /// # let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("packs/ru");
    /// # let pack = LanguagePack::load(&dir).expect("the shipped pack is valid");
    /// let mut rules = Rules::new(&pack, 3, None, 42);
    /// assert!(rules.apply(&pack, 1, Move::Pass { discard: vec![] }).is_err()); // not p1's turn
    /// rules.apply(&pack, 0, Move::Pass { discard: vec![0, 1] }).expect("a pass is always legal");
    /// assert_eq!(rules.current(), 1);
    /// assert_eq!(rules.discarded(), 2);
    /// ```
    pub fn apply(&mut self, pack: &LanguagePack, player: usize, mv: Move) -> Result<(), MoveError> {
        self.validate(pack, player, &mv)?;
        match mv {
            Move::Pass { discard } => self.pass(player, discard),
            Move::Claim => self.claim(pack, player),
            Move::Leave => self.leave(player),
            Move::Prove { word } => self.prove(pack, player, &word),
            Move::GiveUp => self.give_up(player),
            Move::Place { .. }
            | Move::Double { .. }
            | Move::Delete { .. }
            | Move::Replace { .. }
            | Move::Swap { .. } => {
                let change = self.plan_change(pack, player, &mv)?;
                self.change(pack, player, change);
            }
        }
        Ok(())
    }

    /// The acting player ran out of time (plan default 10): a move step
    /// becomes a pass with no discards, a claim prompt claims the word, and
    /// Prove It fails. Does nothing once the game is over.
    pub fn timeout(&mut self, pack: &LanguagePack) {
        let Some(player) = self.acting_player() else {
            return;
        };
        let mv = match self.phase {
            Phase::Move => Move::Pass { discard: vec![] },
            Phase::ClaimPrompt { .. } => Move::Claim,
            Phase::ProveIt { .. } | Phase::Finished => Move::GiveUp,
        };
        self.apply(pack, player, mv)
            .expect("pass, claim and give up are always legal for the acting player");
    }

    /// `player` left the game: their hand is discarded and their turns are
    /// skipped. If they had to act, the game moves on as if they had passed,
    /// left the word, or (for Prove It) the Chain is cleared and the Pot kept.
    pub fn forfeit(&mut self, player: usize) {
        if !self.is_active(player) || self.is_finished() {
            return;
        }
        self.active[player] = false;
        self.discarded += card_count(self.hands[player].len());
        self.hands[player].clear();
        self.push_log(Event::Forfeited { player });

        if self.active_count() == 0 {
            self.phase = Phase::Finished;
            return;
        }
        match self.phase {
            Phase::ProveIt { prover } if prover == player => {
                self.push_log(Event::ChainDropped {
                    chain: to_word(&self.chain),
                });
                self.clear_chain();
            }
            Phase::Move if self.current == player => self.end_turn(false),
            Phase::ClaimPrompt { .. } if self.current == player => self.leave(player),
            Phase::Move | Phase::ClaimPrompt { .. } | Phase::ProveIt { .. } | Phase::Finished => {}
        }
        let active = self.active_count();
        if let Some(left) = &mut self.final_turns_left {
            *left = (*left).min(active);
        }
        self.check_gridlock();
    }

    fn check_actor(&self, player: usize) -> Result<(), MoveError> {
        if self.is_finished() {
            return Err(MoveError::GameOver);
        }
        if !self.is_active(player) {
            return Err(MoveError::Forfeited);
        }
        if self.acting_player() != Some(player) {
            return Err(MoveError::NotYourTurn);
        }
        Ok(())
    }

    fn check_pass(&self, player: usize, discard: &[usize]) -> Result<(), MoveError> {
        if discard.len() > MAX_PASS_DISCARDS {
            return Err(MoveError::TooManyDiscards);
        }
        check_distinct(self.hand(player), discard)
    }

    fn check_proof(&self, pack: &LanguagePack, word: &str) -> Result<(), MoveError> {
        let normalized = pack
            .normalize_word(word.trim())
            .ok_or_else(|| MoveError::NotAWord(word.trim().to_string()))?;
        if !pack.contains(&normalized) {
            return Err(MoveError::NotAWord(normalized));
        }
        if normalized.chars().count() <= self.chain.len() {
            return Err(MoveError::ProofTooShort);
        }
        if !reachable_by_inserting(&self.chain, &normalized) {
            return Err(MoveError::ProofUnreachable(normalized));
        }
        Ok(())
    }

    /// Work out what a Chain-changing move would do.
    fn plan_change(
        &self,
        pack: &LanguagePack,
        player: usize,
        mv: &Move,
    ) -> Result<Change, MoveError> {
        let hand = self.hand(player);
        let mut chain = self.chain.clone();
        let (used, discarded, kind) = match mv {
            Move::Place { card, letter, pos } => {
                let letter = letter_from(pack, hand, *card, *letter)?;
                insert(&mut chain, *pos, letter)?;
                (vec![*card], 0, ChangeKind::Place)
            }
            Move::Double {
                card,
                first,
                second,
            } => {
                expect_card(hand, *card, Card::Double)?;
                for placement in [first, second] {
                    let letter = letter_from(pack, hand, placement.card, placement.letter)?;
                    insert(&mut chain, placement.pos, letter)?;
                }
                (vec![*card, first.card, second.card], 1, ChangeKind::Double)
            }
            Move::Delete { card, pos } => {
                expect_card(hand, *card, Card::Delete)?;
                if *pos >= chain.len() {
                    return Err(MoveError::BadPosition(*pos));
                }
                if chain.len() == 1 {
                    return Err(MoveError::WouldEmptyChain);
                }
                chain.remove(*pos);
                (vec![*card], 2, ChangeKind::Delete)
            }
            Move::Replace { card, pos, with } => {
                expect_card(hand, *card, Card::Replace)?;
                let letter = letter_from(pack, hand, with.card, with.letter)?;
                let slot = chain.get_mut(*pos).ok_or(MoveError::BadPosition(*pos))?;
                *slot = letter;
                (vec![*card, with.card], 2, ChangeKind::Replace)
            }
            Move::Swap { card, pos } => {
                expect_card(hand, *card, Card::Swap)?;
                if pos.saturating_add(1) >= chain.len() {
                    return Err(MoveError::BadPosition(*pos));
                }
                chain.swap(*pos, *pos + 1);
                (vec![*card], 1, ChangeKind::Swap)
            }
            Move::Pass { .. } | Move::Claim | Move::Leave | Move::Prove { .. } | Move::GiveUp => {
                return Err(MoveError::WrongPhase);
            }
        };
        check_distinct(hand, &used)?;
        if chain == self.chain {
            return Err(MoveError::NoChange);
        }
        if self.prev_turn_start.as_ref() == Some(&chain) {
            return Err(MoveError::Undo);
        }
        Ok(Change {
            chain,
            used,
            discarded,
            kind,
        })
    }

    fn change(&mut self, pack: &LanguagePack, player: usize, change: Change) {
        remove_cards(&mut self.hands[player], change.used);
        self.chain = change.chain;
        self.discarded += change.discarded;
        self.last_changer = Some(player);
        self.passes_in_row = 0;
        self.push_log(Event::Changed {
            player,
            change: change.kind,
            chain: to_word(&self.chain),
        });
        let word = to_word(&self.chain);
        if self.chain.len() >= pack.min_word_len() && pack.contains(&word) {
            let bonus = self.chain.iter().filter(|&&c| pack.is_bonus(c)).count();
            let points = card_count(self.chain.len()) + self.pot + card_count(bonus);
            self.phase = Phase::ClaimPrompt {
                points: points_from(points),
            };
        } else {
            self.grow_pot();
            self.end_turn(false);
        }
    }

    fn pass(&mut self, player: usize, mut discard: Vec<usize>) {
        let count = discard.len();
        discard.sort_unstable();
        remove_cards(&mut self.hands[player], discard);
        self.discarded += card_count(count);
        self.passes_in_row += 1;
        self.push_log(Event::Passed {
            player,
            discarded: count,
        });
        self.end_turn(false);
        self.check_gridlock();
    }

    fn claim(&mut self, pack: &LanguagePack, player: usize) {
        let Phase::ClaimPrompt { points } = self.phase else {
            return;
        };
        debug_assert!(pack.contains(&to_word(&self.chain)));
        self.scores[player] += points;
        self.push_log(Event::Claimed {
            player,
            word: to_word(&self.chain),
            points,
        });
        self.pot = 0;
        self.clear_chain();
        if !self.finish_if_target_reached(player) {
            self.end_turn(true);
        }
    }

    fn leave(&mut self, player: usize) {
        self.push_log(Event::LeftWord {
            player,
            word: to_word(&self.chain),
        });
        self.grow_pot();
        self.end_turn(false);
    }

    fn prove(&mut self, pack: &LanguagePack, player: usize, word: &str) {
        let word = pack.normalize_word(word.trim()).unwrap_or_default();
        self.scores[player] += PROVE_IT_POINTS;
        self.push_log(Event::Proved { player, word });
        self.clear_chain();
        self.finish_if_target_reached(player);
    }

    fn give_up(&mut self, player: usize) {
        self.scores[player] -= PROVE_IT_POINTS;
        self.push_log(Event::ProofFailed {
            player,
            chain: to_word(&self.chain),
        });
        self.pot = 0;
        self.clear_chain();
    }

    /// Clear the Chain after a claim or Gridlock; the Pot is left as is.
    fn clear_chain(&mut self) {
        self.discarded += card_count(self.chain.len());
        self.chain.clear();
        self.turn_start.clear();
        self.prev_turn_start = None;
        self.last_changer = None;
        self.passes_in_row = 0;
        if matches!(self.phase, Phase::ProveIt { .. }) {
            self.phase = Phase::Move;
        }
    }

    fn grow_pot(&mut self) {
        self.pot = (self.pot + 1).min(POT_CAP);
    }

    fn finish_if_target_reached(&mut self, player: usize) -> bool {
        if self.scores[player] >= self.target {
            self.phase = Phase::Finished;
        }
        self.is_finished()
    }

    /// Refill the current player's hand and hand the turn to the next player,
    /// or end the game after the final round. `cleared` means the Chain was
    /// just cleared, which resets No-Undo.
    fn end_turn(&mut self, cleared: bool) {
        let player = self.current;
        if self.is_active(player) {
            while self.hands[player].len() < HAND_SIZE {
                let Some(card) = self.deck.pop() else { break };
                self.hands[player].push(card);
            }
        }
        let start = std::mem::take(&mut self.turn_start);
        self.prev_turn_start = (!cleared).then_some(start);

        match &mut self.final_turns_left {
            Some(left) => {
                *left = left.saturating_sub(1);
                if *left == 0 {
                    self.phase = Phase::Finished;
                    return;
                }
            }
            None if self.deck.is_empty() => {
                self.final_turns_left = Some(self.active_count());
                self.push_log(Event::FinalRound);
            }
            None => {}
        }
        match self.next_active(player) {
            Some(next) => {
                self.current = next;
                self.turn_start = self.chain.clone();
                self.phase = Phase::Move;
            }
            None => self.phase = Phase::Finished,
        }
    }

    /// Start Prove It if enough players passed in a row on a non-empty Chain.
    fn check_gridlock(&mut self) {
        if self.phase != Phase::Move
            || self.chain.is_empty()
            || self.passes_in_row < gridlock_passes(self.active_count())
        {
            return;
        }
        let chain = to_word(&self.chain);
        match self.last_changer.filter(|&p| self.is_active(p)) {
            Some(prover) => {
                self.push_log(Event::Gridlock { prover, chain });
                self.phase = Phase::ProveIt { prover };
            }
            None => {
                self.push_log(Event::ChainDropped { chain });
                self.clear_chain();
            }
        }
    }

    fn active_count(&self) -> usize {
        self.active.iter().filter(|&&a| a).count()
    }

    /// The next active player after `player`, wrapping around; `player`
    /// itself if it is the only one left.
    fn next_active(&self, player: usize) -> Option<usize> {
        let n = self.players();
        (1..=n)
            .map(|step| (player + step) % n)
            .find(|&p| self.active[p])
    }

    fn push_log(&mut self, event: Event) {
        self.log.push(event);
        if self.log.len() > LOG_LIMIT {
            self.log.remove(0);
        }
    }
}

/// The letter a hand card supplies: its own letter, or a WILD's named letter.
fn letter_from(
    pack: &LanguagePack,
    hand: &[Card],
    card: usize,
    named: Option<char>,
) -> Result<char, MoveError> {
    match hand.get(card) {
        None => Err(MoveError::NoSuchCard(card)),
        Some(Card::Letter(letter)) => Ok(*letter),
        Some(Card::Wild) => {
            let named = named.ok_or(MoveError::WildNeedsLetter)?;
            pack.normalize_letter(named)
                .ok_or(MoveError::UnknownLetter(named))
        }
        Some(_) => Err(MoveError::NotALetter(card)),
    }
}

fn expect_card(hand: &[Card], card: usize, expected: Card) -> Result<(), MoveError> {
    match hand.get(card) {
        None => Err(MoveError::NoSuchCard(card)),
        Some(&actual) if actual == expected => Ok(()),
        Some(_) => Err(MoveError::WrongCard { card, expected }),
    }
}

fn insert(chain: &mut Vec<char>, pos: usize, letter: char) -> Result<(), MoveError> {
    if pos > chain.len() {
        return Err(MoveError::BadPosition(pos));
    }
    chain.insert(pos, letter);
    Ok(())
}

/// Every index is in `hand` and none repeats.
fn check_distinct(hand: &[Card], indices: &[usize]) -> Result<(), MoveError> {
    for (i, &card) in indices.iter().enumerate() {
        if card >= hand.len() {
            return Err(MoveError::NoSuchCard(card));
        }
        if indices[..i].contains(&card) {
            return Err(MoveError::CardUsedTwice(card));
        }
    }
    Ok(())
}

/// Remove the cards at `indices` (distinct, in range) from `hand`.
fn remove_cards(hand: &mut Vec<Card>, mut indices: Vec<usize>) {
    // Remove from the back so earlier indices stay valid.
    indices.sort_unstable_by(|a, b| b.cmp(a));
    for index in indices {
        hand.remove(index);
    }
}

/// Card and letter counts are tiny (at most 120), so this never saturates.
fn card_count(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

fn points_from(points: u32) -> i32 {
    i32::try_from(points).unwrap_or(i32::MAX)
}

#[cfg(test)]
mod tests;
