//! Cards and the deck (concept sections 2.1, 3 and 6).

use rand::{SeedableRng, seq::SliceRandom};
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};

use crate::pack::LanguagePack;

/// How many of each action card the deck holds (concept section 3).
pub const ACTION_CARDS: [(Card, u32); 5] = [
    (Card::Double, 4),
    (Card::Delete, 5),
    (Card::Replace, 4),
    (Card::Swap, 3),
    (Card::Wild, 4),
];

/// One card in a hand or in the deck.
///
/// Serialized as `{"letter": "А"}` for letter cards and as a plain string
/// (`"double"`, `"wild"`, ...) for action cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Card {
    /// A letter of the pack's alphabet, already normalized.
    Letter(char),
    /// Place 2 letters from your hand, each anywhere.
    Double,
    /// Remove 1 letter from the Chain.
    Delete,
    /// Swap 1 letter in the Chain for 1 letter from your hand.
    Replace,
    /// Exchange two adjacent letters in the Chain.
    Swap,
    /// Acts as a letter card of any letter you name.
    Wild,
}

impl Card {
    /// True for cards that can supply a letter: letter cards and WILD.
    pub fn is_letter_source(self) -> bool {
        matches!(self, Card::Letter(_) | Card::Wild)
    }
}

/// Build the full deck for `pack` and shuffle it with `seed`.
///
/// The same pack and seed always give the same order, so a match can be
/// replayed. Cards are drawn from the end of the returned vector.
///
/// # Examples
/// ```
/// # use turn_game_chaos::{cards::{Card, shuffled_deck}, pack::LanguagePack};
/// # let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("packs/ru");
/// # let pack = LanguagePack::load(&dir).expect("the shipped pack is valid");
/// let deck = shuffled_deck(&pack, 7);
/// assert_eq!(deck.len(), 120);
/// assert_eq!(deck.iter().filter(|card| **card == Card::Wild).count(), 4);
/// assert_eq!(deck, shuffled_deck(&pack, 7));
/// ```
pub fn shuffled_deck(pack: &LanguagePack, seed: u64) -> Vec<Card> {
    let letters = pack
        .letter_counts()
        .flat_map(|(letter, count)| (0..count).map(move |_| Card::Letter(letter)));
    let actions = ACTION_CARDS
        .iter()
        .flat_map(|&(card, count)| (0..count).map(move |_| card));
    let mut deck: Vec<Card> = letters.chain(actions).collect();
    deck.shuffle(&mut ChaCha8Rng::seed_from_u64(seed));
    deck
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_json_shape() {
        let json = serde_json::to_string(&[Card::Letter('Я'), Card::Double]).unwrap();
        assert_eq!(json, r#"[{"letter":"Я"},"double"]"#);
        let back: Vec<Card> = serde_json::from_str(&json).unwrap();
        assert_eq!(back, vec![Card::Letter('Я'), Card::Double]);
    }

    #[test]
    fn different_seeds_shuffle_differently() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("packs/ru");
        let pack = LanguagePack::load(&dir).unwrap();
        assert_ne!(shuffled_deck(&pack, 1), shuffled_deck(&pack, 2));
        let deck = shuffled_deck(&pack, 1);
        assert_eq!(
            deck.iter().filter(|c| matches!(c, Card::Letter(_))).count(),
            100
        );
        assert!(!deck.contains(&Card::Letter('Ъ')), "Ъ has no cards");
    }
}
