//! Word Chaos for turn-core: players take turns inserting letters into a
//! shared Chain, sabotage it with action cards, and claim the words they make.
//!
//! Rules: `../chaos/concept_v2.2.MD`. Implementation plan:
//! `word_chaos_plan.MD` in the workspace root.
//!
//! - [`pack`]: language packs (alphabet, letter cards, word list).
//! - [`cards`]: the cards and the shuffled deck.
//! - [`chain`]: helpers for the shared Chain.
//! - [`rules`]: the turn rules as a pure state machine.
//! - [`game`]: the turn-core `Game` implementation, [`WordChaos`].
//!
//! A server must call [`install_packs`] before registering [`WordChaos`].

pub mod cards;
pub mod chain;
pub mod game;
pub mod pack;
pub mod rules;

pub use game::{ChaosSettings, ChaosState, ChaosView, WordChaos};
pub use pack::{DEFAULT_LANGUAGE, LanguagePack, PackError, install_packs, language_pack};
pub use rules::Move;
