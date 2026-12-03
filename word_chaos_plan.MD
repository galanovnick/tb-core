# Word Chaos — Implementation Plan

> Source of rules: `../chaos/concept_v2.2.MD` (sections 2–6).
> Target: a new game crate in this workspace, added the same way as `games/tictactoe`, with **no changes under `crates/` or `web/turn-client/`**.

## 1. Decisions

| Topic | Decision |
| :--- | :--- |
| Platform | Online, server-authoritative game on turn-core. Rust holds all rules and word checks; the browser only renders (vanilla JS + Pico CSS, like tictactoe). No WASM is needed. |
| Language and words | Not hard-coded. A **language pack** (alphabet with letter counts, bonus letters, minimum word length, letter folding, word list, blocklist) is loaded from a folder given at startup; each room picks one with the `language` setting. **Russian (`ru`) is the first pack and the default**: 16,013 common singular nouns (see `games/chaos/packs/ru/SOURCES.md`). Only nouns for now. |
| Claiming | No Challenge vote online. After your move, if the Chain is a valid word, you are asked **Claim for N / Leave it**. Rule 4.4 (failed claims) does not apply online. |
| Bots | Skipped for now (milestone 4). A room needs 3-6 human players. |
| Turn timer | Optional room setting, default 60 s. |

## 2. Rule details the concept leaves open (defaults chosen)

These are the defaults the code will use. Each is one constant or one branch, so any of them can be changed later.

1. **WILD is a letter card** everywhere a letter is needed: in a plain placement, in DOUBLE, and as REPLACE's new letter.
2. **Rare-letter bonus** counts the letters of the final word, whether they came from a letter card or a WILD. Bonus letters come from the language pack (Russian: Щ, Ъ, Э, Ю).
3. **Discard pile:** cards leaving the Chain (DELETE, REPLACE, claim, Gridlock) and passed cards are discarded. The discard pile is never reshuffled.
4. **DELETE may not empty the Chain.** DELETE, REPLACE and SWAP need a Chain of 1, 1 and 2+ letters.
5. **Gridlock** only happens on a non-empty Chain, and the threshold uses players still in the game: `min(active - 1, 3)` passes in a row.
6. **Prove It:** the player may retry until a valid word is submitted, they press **Give up**, or the timer runs out (= failure). If the last changer has left the game, the Chain is cleared and the Pot is kept, with no score change.
7. **Deck-out:** when the draw pile becomes empty, every player gets one more turn, starting with the next player, then the game ends.
8. **Target reached** ends the game immediately, after that turn's scoring. Default target: 30 for 3–4 players, 25 for 5–6; a room may override it.
9. **Scores may go negative.** Ties share a rank in the final `Ranked` outcome.
10. **Timeouts:** in the move step, the player passes without discarding; at the claim prompt, the word is claimed; during Prove It, it fails.
11. **Seating:** turn order is shuffled from the match seed (rule 2.2).
12. **Letters** are Unicode characters, uppercased, so packs for other alphabets work.
13. **Hidden information:** each player sees only their own hand. Everyone sees the Chain, Pot, scores, hand sizes, draw-pile and discard counts, and a log of recent moves.
14. **Every move must change the Chain.** A REPLACE with the same letter or a SWAP of two equal letters is rejected.
15. **No-Undo** applies only to moves that change the Chain, never to passes. It resets when the Chain is cleared (claim or Gridlock).
16. **After Prove It**, the turn goes to the player after the last one who passed (with 3–4 players, that is the prover).
17. **Prove It is not a turn:** the prover plays no cards and does not refill.

## 3. Architecture

```text
games/chaos/                    crate turn-game-chaos
├── src/
│   ├── lib.rs                  Game trait impl: settings, views, deadlines, forfeit, outcome
│   ├── pack.rs                 LanguagePack: loading, validation, global registry (OnceLock)
│   ├── cards.rs                Card, ActionKind, deck building from a pack
│   ├── chain.rs                Chain ops: insert, delete, replace, swap, subsequence check
│   ├── rules.rs                Turn phases, move validation/application, Pot, Gridlock, scoring
│   └── bot.rs                  Builder / Saboteur move choice
├── packs/ru/                   pack.json (letters, bonus letters, min length, folding), words.txt, blocked.txt, SOURCES.md
├── tools/build_ru_nouns.py     regenerates packs/ru/words.txt from the frequency dictionary
└── web/                        index.html, app.js, style.css
```

- **Language packs and the pure `Game` trait.** `Game` functions take no `self`, so the word list cannot be passed in. `apps/server` calls `turn_game_chaos::install_packs(dir)` once at startup (directory from `CHAOS_PACKS_DIR`, default `games/chaos/packs`). Packs live in a `OnceLock` registry; the room state stores only the language id. `validate_settings` rejects unknown languages.
- **Randomness:** the deck order and bot choices come from a seeded RNG kept in the state (`rand_chacha` with serde support), so a reloaded room continues identically.
- **Turn phases:** `Move` → (`ClaimPrompt` if the result is a word) → end of turn (refill, Pot, next player). On Gridlock: `ProveIt { player }`.
- **Actions (JSON):** `Place { card, pos }`, `Double { cards: [a, b], positions }`, `Delete { pos }`, `Replace { pos, card }`, `Swap { pos }`, `Wild { letter, pos }` (also usable inside Double/Replace), `Pass { discard: [..≤2] }`, `Claim`, `Leave`, `Prove { word }`, `GiveUp`.
- **Bots without engine changes:** bot seat ids (`bot1`, ...) live only in the game state. When it is a bot's turn, `deadline()` returns `now + ~1.2 s`, and `on_deadline` plays the bot's move. The same mechanism runs the human turn timer.
  - *Engine limit:* the engine counts only human seats. If a human leaves and exactly one human remains, the engine declares that human the winner even if bots are still playing. Acceptable for v1; document it.
- **Settings:** `{ language: "ru", target: null, turn_seconds: 60 | null }` (milestone 4 adds `bots: 0..=5`). Omitting `turn_seconds` gives 60; `null` turns the timer off. Every accepted action restarts the timer for whoever acts next.
- **Outcome:** `Ranked`. Players still in the game come first, by score; players who left come last. Equal players share a rank. With bots, `min_players` is 1; `initial_state` checks that humans + bots is 3–6.

## 4. Milestones

| # | Milestone | Done when |
| :---: | :--- | :--- |
| 1 | **Language packs** (done): format, loader, validation, process-wide registry, Russian pack | Unit tests load the pack; invalid packs give clear errors |
| 2 | **Rules core** (done; `cards.rs`, `chain.rs`, `rules.rs`): Chain ops, deck, all 7 move types, No-Undo, claim prompt, Pot with cap, Gridlock thresholds, Prove It, deck-out and target end | Unit tests reproduce every example in the concept (`YE → YWE`, the `WEEK` cases, Pot cap, Gridlock at 3–6 players) |
| 3 | **`Game` impl** (done; `game.rs`, game id `chaos`): settings, per-player views, turn timer deadlines, forfeit, `Ranked` outcome | A seeded full game with scripted moves ends correctly; view tests prove hands stay hidden |
| 4 | **Bots** (skipped for now): Builder and Saboteur, driven by deadlines | 200 seeded bot-only games finish with no panic, and turns per game land near the simulator's figures (45–55) |
| 5 | **Web UI** (first version done, no animations): create/join room with settings, Chain with insert slots, hand, step-by-step action flows, claim prompt, Prove It input, Pot/scores/deck, countdown, move log, light/dark toggle | Played end to end in the browser pane against 2 bots |
| 6 | **Deployment** (registered and mounted at `/chaos/`; `CHAOS_PACKS_DIR` read in `apps/server`): register in `apps/server`, mount `/chaos`, `CHAOS_PACKS_DIR` in `ServerConfig` docs | `cargo run -p game-server` serves `/chaos/`; pre-commit checklist passes |
| 7 | **Playtest support** (optional): count words left unclaimed and later twisted, show them on the end screen | Answers the concept's key question: do people leave words as bait? |

Each milestone ends with `cargo fmt --check`, `cargo clippy -D warnings` and `cargo test --workspace`.

## 5. Not in this plan
- Physical card print-outs.
- Other languages and word classes beyond singular nouns (the format supports them; the content is separate work).
- Everything in concept section 7 (temporary effects, abilities, Salvage, REVERSE).
