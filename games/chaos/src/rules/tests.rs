use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;

use super::*;

/// A small Latin pack, so the concept's English examples read as written.
fn mini_pack() -> LanguagePack {
    let letters: Vec<String> = ('A'..='Z').map(|c| format!("\"{c}\": 4")).collect();
    let meta = format!(
        r#"{{"id": "mini", "name": "Mini", "min_word_len": 4,
            "letters": {{{}}}, "bonus_letters": ["J", "Q", "X", "Z"]}}"#,
        letters.join(", ")
    );
    let words = "week weak weeks weekend yawn yawned yawns jazz cat cats dome mode";
    LanguagePack::parse(&meta, &words.replace(' ', "\n"), "").unwrap()
}

fn ru_pack() -> LanguagePack {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("packs/ru");
    LanguagePack::load(&dir).unwrap()
}

fn chars(text: &str) -> Vec<char> {
    text.chars().collect()
}

/// Hand notation: letters are letter cards; `+` DOUBLE, `-` DELETE,
/// `/` REPLACE, `~` SWAP, `*` WILD.
fn hand(text: &str) -> Vec<Card> {
    text.chars()
        .map(|c| match c {
            '+' => Card::Double,
            '-' => Card::Delete,
            '/' => Card::Replace,
            '~' => Card::Swap,
            '*' => Card::Wild,
            letter => Card::Letter(letter),
        })
        .collect()
}

/// A game where it is `current`'s turn, the Chain is `chain` (made by the
/// player before `current`), and hands are as given (missing ones empty).
fn rig(players: usize, current: usize, chain: &str, hands: &[&str]) -> Rules {
    let mut rules = Rules::new(&mini_pack(), players, None, 1);
    rules.hands = (0..players)
        .map(|p| hands.get(p).map_or_else(Vec::new, |h| hand(h)))
        .collect();
    rules.chain = chars(chain);
    rules.turn_start = rules.chain.clone();
    rules.current = current;
    if !chain.is_empty() {
        rules.last_changer = Some((current + players - 1) % players);
    }
    rules
}

fn place(card: usize, pos: usize) -> Move {
    Move::Place {
        card,
        letter: None,
        pos,
    }
}

fn pass() -> Move {
    Move::Pass { discard: vec![] }
}

#[test]
fn place_inserts_anywhere_and_grows_the_pot() {
    let pack = mini_pack();
    let mut rules = rig(3, 0, "CW", &["R"]);
    rules.apply(&pack, 0, place(0, 1)).unwrap();
    assert_eq!(rules.chain(), chars("CRW"));
    assert_eq!(rules.pot(), 1);
    assert_eq!(rules.current(), 1);
    assert_eq!(rules.hand(0).len(), HAND_SIZE, "refilled");
    assert_eq!(rules.passes_in_row(), 0);
    assert!(matches!(
        rules.log().last(),
        Some(Event::Changed { player: 0, change: ChangeKind::Place, chain }) if chain == "CRW"
    ));
}

#[test]
fn positions_and_cards_are_checked() {
    let pack = mini_pack();
    let rules = rig(3, 0, "AB", &["C-"]);
    assert_eq!(
        rules.validate(&pack, 0, &place(0, 3)),
        Err(MoveError::BadPosition(3))
    );
    assert_eq!(
        rules.validate(&pack, 0, &place(5, 0)),
        Err(MoveError::NoSuchCard(5))
    );
    assert_eq!(
        rules.validate(&pack, 0, &place(1, 0)),
        Err(MoveError::NotALetter(1))
    );
    assert_eq!(
        rules.validate(&pack, 1, &place(0, 0)),
        Err(MoveError::NotYourTurn)
    );
    assert_eq!(
        rules.validate(&pack, 0, &Move::Claim),
        Err(MoveError::WrongPhase)
    );
    assert_eq!(
        rules.validate(&pack, 0, &Move::Swap { card: 0, pos: 0 }),
        Err(MoveError::WrongCard {
            card: 0,
            expected: Card::Swap
        })
    );
}

/// Concept 2.4: Bob turns `YE` into `YWE`; Carol may not DELETE the `W`, but
/// may DELETE the `Y` or place a letter.
#[test]
fn no_undo_example() {
    let pack = mini_pack();
    let mut rules = rig(3, 1, "YE", &["", "W", "-A"]);
    rules.apply(&pack, 1, place(0, 1)).unwrap();
    assert_eq!(rules.chain(), chars("YWE"));

    let undo = Move::Delete { card: 0, pos: 1 };
    assert_eq!(rules.validate(&pack, 2, &undo), Err(MoveError::Undo));
    assert_eq!(
        rules.validate(&pack, 2, &Move::Delete { card: 0, pos: 0 }),
        Ok(())
    );
    rules.apply(&pack, 2, place(1, 1)).unwrap();
    assert_eq!(rules.chain(), chars("YAWE"));
}

#[test]
fn delete_replace_swap_rules() {
    let pack = mini_pack();
    let rules = rig(3, 0, "A", &["-"]);
    assert_eq!(
        rules.validate(&pack, 0, &Move::Delete { card: 0, pos: 0 }),
        Err(MoveError::WouldEmptyChain)
    );

    let rules = rig(3, 0, "AAB", &["/A~"]);
    let same = Move::Replace {
        card: 0,
        pos: 0,
        with: LetterPlay {
            card: 1,
            letter: None,
        },
    };
    assert_eq!(rules.validate(&pack, 0, &same), Err(MoveError::NoChange));
    assert_eq!(
        rules.validate(&pack, 0, &Move::Swap { card: 2, pos: 0 }),
        Err(MoveError::NoChange)
    );
    assert_eq!(
        rules.validate(&pack, 0, &Move::Swap { card: 2, pos: 2 }),
        Err(MoveError::BadPosition(2))
    );

    let mut rules = rig(3, 0, "ABC", &["~"]);
    rules
        .apply(&pack, 0, Move::Swap { card: 0, pos: 1 })
        .unwrap();
    assert_eq!(rules.chain(), chars("ACB"));
    assert_eq!(rules.discarded(), 1);
}

#[test]
fn double_with_a_wild() {
    let pack = mini_pack();
    let mut rules = rig(3, 0, "WK", &["+*E"]);
    let double = Move::Double {
        card: 0,
        first: Placement {
            card: 2,
            letter: None,
            pos: 1,
        },
        second: Placement {
            card: 1,
            letter: Some('e'),
            pos: 2,
        },
    };
    rules.apply(&pack, 0, double).unwrap();
    assert_eq!(rules.chain(), chars("WEEK"));
    assert_eq!(rules.phase(), &Phase::ClaimPrompt { points: 4 });
    assert!(
        rules.hand(0).is_empty(),
        "no refill before the claim decision"
    );
    assert_eq!(rules.discarded(), 1);
}

#[test]
fn wild_and_card_reuse_errors() {
    let pack = mini_pack();
    let rules = rig(3, 0, "", &["*+"]);
    assert_eq!(
        rules.validate(&pack, 0, &place(0, 0)),
        Err(MoveError::WildNeedsLetter)
    );
    let foreign = Move::Place {
        card: 0,
        letter: Some('ж'),
        pos: 0,
    };
    assert_eq!(
        rules.validate(&pack, 0, &foreign),
        Err(MoveError::UnknownLetter('ж'))
    );
    let twice = Move::Double {
        card: 1,
        first: Placement {
            card: 0,
            letter: Some('a'),
            pos: 0,
        },
        second: Placement {
            card: 0,
            letter: Some('b'),
            pos: 0,
        },
    };
    assert_eq!(
        rules.validate(&pack, 0, &twice),
        Err(MoveError::CardUsedTwice(0))
    );
}

/// Score = length + Pot + 1 per bonus letter; the Chain and Pot clear.
#[test]
fn claim_scores_length_pot_and_bonus() {
    let pack = mini_pack();
    let mut rules = rig(3, 0, "JAZ", &["Z"]);
    rules.pot = 3;
    rules.apply(&pack, 0, place(0, 3)).unwrap();
    assert_eq!(rules.phase(), &Phase::ClaimPrompt { points: 4 + 3 + 3 });
    rules.apply(&pack, 0, Move::Claim).unwrap();
    assert_eq!(rules.scores(), [10, 0, 0]);
    assert!(rules.chain().is_empty());
    assert_eq!(rules.pot(), 0);
    assert_eq!(rules.current(), 1);
    assert_eq!(rules.discarded(), 4);
    assert_eq!(rules.prev_turn_start, None);
}

#[test]
fn short_words_get_no_prompt() {
    let pack = mini_pack();
    let mut rules = rig(3, 0, "CA", &["T"]);
    rules.apply(&pack, 0, place(0, 2)).unwrap();
    assert_eq!(rules.chain(), chars("CAT"));
    assert_eq!(rules.phase(), &Phase::Move, "CAT is under min_word_len");
    assert_eq!(rules.pot(), 1);
}

/// Concept 4.1: a word left unclaimed can't be claimed as it stands, but the
/// next player can twist it into another word.
#[test]
fn leaving_a_word_for_the_next_player() {
    let pack = mini_pack();
    let mut rules = rig(3, 0, "WEE", &["K", "S/A"]);
    rules.apply(&pack, 0, place(0, 3)).unwrap();
    rules.apply(&pack, 0, Move::Leave).unwrap();
    assert_eq!(rules.pot(), 1);
    assert_eq!(rules.current(), 1);
    assert_eq!(
        rules.validate(&pack, 1, &Move::Claim),
        Err(MoveError::WrongPhase)
    );

    let mut twist = rules.clone();
    let replace = Move::Replace {
        card: 1,
        pos: 2,
        with: LetterPlay {
            card: 2,
            letter: None,
        },
    };
    twist.apply(&pack, 1, replace).unwrap();
    assert_eq!(twist.chain(), chars("WEAK"));
    assert_eq!(twist.phase(), &Phase::ClaimPrompt { points: 5 });

    rules.apply(&pack, 1, place(0, 4)).unwrap();
    assert_eq!(rules.phase(), &Phase::ClaimPrompt { points: 6 });
    rules.apply(&pack, 1, Move::Claim).unwrap();
    assert_eq!(rules.scores(), [0, 6, 0]);
}

#[test]
fn pot_is_capped_and_passes_add_nothing() {
    let pack = mini_pack();
    let mut rules = rig(3, 0, "QQ", &["X", "AB"]);
    rules.pot = POT_CAP;
    rules.apply(&pack, 0, place(0, 0)).unwrap();
    assert_eq!(rules.pot(), POT_CAP);
    rules.pot = 4;
    rules
        .apply(
            &pack,
            1,
            Move::Pass {
                discard: vec![1, 0],
            },
        )
        .unwrap();
    assert_eq!(rules.pot(), 4);
    assert_eq!(rules.discarded(), 2);
    assert_eq!(
        rules.validate(
            &pack,
            2,
            &Move::Pass {
                discard: vec![0, 1, 2]
            }
        ),
        Err(MoveError::TooManyDiscards)
    );
}

/// Concept 4.3: Gridlock after `min(N - 1, 3)` passes in a row.
#[test]
fn gridlock_thresholds() {
    let pack = mini_pack();
    for players in 3..=6 {
        let mut rules = rig(players, 1, "QX", &[]);
        let needed = gridlock_passes(players);
        for step in 0..needed {
            assert_eq!(
                rules.phase(),
                &Phase::Move,
                "{players} players, pass {step}"
            );
            let player = rules.current();
            rules.apply(&pack, player, pass()).unwrap();
        }
        assert_eq!(
            rules.phase(),
            &Phase::ProveIt { prover: 0 },
            "{players} players"
        );
        assert_eq!(rules.acting_player(), Some(0));
        assert_eq!(rules.current(), (1 + needed) % players);
    }
}

#[test]
fn passes_on_an_empty_chain_never_gridlock() {
    let pack = mini_pack();
    let mut rules = rig(3, 0, "", &[]);
    for _ in 0..6 {
        let player = rules.current();
        rules.apply(&pack, player, pass()).unwrap();
    }
    assert_eq!(rules.phase(), &Phase::Move);
}

/// Concept 4.3: `WEEK` itself doesn't prove `WEEK`; `weekend` does.
#[test]
fn prove_it_success_keeps_the_pot() {
    let pack = mini_pack();
    let mut rules = rig(3, 1, "WEEK", &[]);
    rules.pot = 5;
    rules.apply(&pack, 1, pass()).unwrap();
    rules.apply(&pack, 2, pass()).unwrap();
    assert_eq!(rules.phase(), &Phase::ProveIt { prover: 0 });

    let prove = |word: &str| Move::Prove { word: word.into() };
    assert_eq!(
        rules.validate(&pack, 0, &prove("week")),
        Err(MoveError::ProofTooShort)
    );
    assert_eq!(
        rules.validate(&pack, 0, &prove("blarg")),
        Err(MoveError::NotAWord("BLARG".into()))
    );
    assert_eq!(
        rules.validate(&pack, 1, &prove("weekend")),
        Err(MoveError::NotYourTurn)
    );
    assert_eq!(
        rules.validate(&pack, 0, &place(0, 0)),
        Err(MoveError::WrongPhase)
    );

    rules.apply(&pack, 0, prove(" Weekend ")).unwrap();
    assert_eq!(rules.scores(), [PROVE_IT_POINTS, 0, 0]);
    assert_eq!(rules.pot(), 5);
    assert!(rules.chain().is_empty());
    assert_eq!(rules.phase(), &Phase::Move);
    assert_eq!(
        rules.current(),
        0,
        "the turn continues after the last passer"
    );
    assert!(matches!(rules.log().last(), Some(Event::Proved { word, .. }) if word == "WEEKEND"));
}

#[test]
fn prove_it_failure_discards_the_pot() {
    let pack = mini_pack();
    let mut rules = rig(3, 1, "NWY", &[]);
    rules.pot = 5;
    rules.apply(&pack, 1, pass()).unwrap();
    rules.apply(&pack, 2, pass()).unwrap();
    assert_eq!(
        rules.validate(
            &pack,
            0,
            &Move::Prove {
                word: "yawned".into()
            }
        ),
        Err(MoveError::ProofUnreachable("YAWNED".into()))
    );
    rules.apply(&pack, 0, Move::GiveUp).unwrap();
    assert_eq!(rules.scores(), [-PROVE_IT_POINTS, 0, 0]);
    assert_eq!(rules.pot(), 0);
    assert!(rules.chain().is_empty());
}

/// Plan default 7: once the draw pile is empty, each player has one more turn.
#[test]
fn final_round_after_deck_out() {
    let pack = mini_pack();
    let mut rules = rig(3, 0, "", &["AB", "C", "D"]);
    rules.deck.truncate(1);
    rules
        .apply(&pack, 0, Move::Pass { discard: vec![0] })
        .unwrap();
    assert_eq!(rules.deck_len(), 0);
    assert_eq!(rules.final_turns_left(), Some(3));
    assert_eq!(rules.log().last(), Some(&Event::FinalRound));
    for player in [1, 2] {
        rules.apply(&pack, player, pass()).unwrap();
        assert!(!rules.is_finished());
    }
    rules.apply(&pack, 0, pass()).unwrap();
    assert!(rules.is_finished());
    assert_eq!(rules.validate(&pack, 1, &pass()), Err(MoveError::GameOver));
}

#[test]
fn reaching_the_target_ends_the_game() {
    let pack = mini_pack();
    let mut rules = rig(3, 0, "DOM", &["E"]);
    rules.target = 4;
    rules.apply(&pack, 0, place(0, 3)).unwrap();
    rules.apply(&pack, 0, Move::Claim).unwrap();
    assert!(rules.is_finished());
    assert_eq!(rules.acting_player(), None);
}

#[test]
fn forfeits_skip_turns_and_drop_proofs() {
    let pack = mini_pack();
    let mut rules = rig(4, 1, "QX", &["", "AB"]);
    rules.forfeit(1);
    assert_eq!(rules.current(), 2);
    assert!(rules.hand(1).is_empty());
    assert_eq!(rules.discarded(), 2);
    assert_eq!(rules.validate(&pack, 1, &pass()), Err(MoveError::Forfeited));

    // Two of the three remaining players passed: with 3 active that is Gridlock.
    let mut rules = rig(4, 1, "QX", &[]);
    rules.apply(&pack, 1, pass()).unwrap();
    rules.apply(&pack, 2, pass()).unwrap();
    assert_eq!(rules.phase(), &Phase::Move);
    rules.forfeit(3);
    assert_eq!(rules.phase(), &Phase::ProveIt { prover: 0 });

    rules.pot = 3;
    rules.forfeit(0);
    assert_eq!(rules.phase(), &Phase::Move);
    assert!(rules.chain().is_empty());
    assert_eq!(rules.pot(), 3, "the Pot is kept");
}

#[test]
fn timeouts() {
    let pack = mini_pack();
    let mut rules = rig(3, 0, "DOM", &["E"]);
    rules.timeout(&pack);
    assert_eq!(rules.current(), 1, "move step: pass");
    assert!(matches!(
        rules.log().last(),
        Some(Event::Passed { player: 0, .. })
    ));

    let mut rules = rig(3, 0, "DOM", &["E"]);
    rules.apply(&pack, 0, place(0, 3)).unwrap();
    rules.timeout(&pack);
    assert_eq!(rules.scores(), [4, 0, 0], "claim prompt: claim");

    let mut rules = rig(3, 1, "QX", &[]);
    rules.apply(&pack, 1, pass()).unwrap();
    rules.apply(&pack, 2, pass()).unwrap();
    rules.timeout(&pack);
    assert_eq!(rules.scores(), [-2, 0, 0], "Prove It: fail");
}

#[test]
fn move_json() {
    let mv: Move = serde_json::from_str(r#"{"type":"place","card":2,"pos":0}"#).unwrap();
    assert_eq!(mv, place(2, 0));
    let mv: Move = serde_json::from_str(
        r#"{"type":"double","card":0,"first":{"card":1,"pos":0},"second":{"card":2,"letter":"я","pos":1}}"#,
    )
    .unwrap();
    assert!(matches!(
        mv,
        Move::Double {
            second: Placement {
                letter: Some('я'),
                ..
            },
            ..
        }
    ));
    let mv: Move = serde_json::from_str(r#"{"type":"pass"}"#).unwrap();
    assert_eq!(mv, pass());
    assert!(serde_json::from_str::<Move>(r#"{"type":"swap","card":0,"pos":1,"extra":1}"#).is_err());
    let phase = serde_json::to_string(&Phase::ProveIt { prover: 2 }).unwrap();
    assert_eq!(phase, r#"{"kind":"prove_it","prover":2}"#);
}

/// Total cards: draw pile + hands + Chain + discard pile.
fn card_total(rules: &Rules) -> usize {
    rules.deck_len()
        + (0..rules.players())
            .map(|p| rules.hand(p).len())
            .sum::<usize>()
        + rules.chain().len()
        + rules.discarded() as usize
}

/// A random legal move for the acting player, trying random candidates.
fn random_move(rules: &Rules, pack: &LanguagePack, rng: &mut ChaCha8Rng) -> Move {
    let player = rules.acting_player().expect("game is running");
    match rules.phase() {
        Phase::ClaimPrompt { .. } => {
            return if rng.random_bool(0.7) {
                Move::Claim
            } else {
                Move::Leave
            };
        }
        Phase::ProveIt { .. } => return Move::GiveUp,
        Phase::Move | Phase::Finished => {}
    }
    let hand_len = rules.hand(player).len().max(1);
    let len = rules.chain().len();
    let letters: Vec<char> = pack.letter_counts().map(|(c, _)| c).collect();
    for _ in 0..30 {
        let card = rng.random_range(0..hand_len);
        let pos = rng.random_range(0..=len);
        let letter = Some(letters[rng.random_range(0..letters.len())]);
        let candidate = match rng.random_range(0..5) {
            0 => Move::Place { card, letter, pos },
            1 => Move::Delete { card, pos },
            2 => Move::Swap { card, pos },
            3 => Move::Replace {
                card,
                pos,
                with: LetterPlay {
                    card: rng.random_range(0..hand_len),
                    letter,
                },
            },
            _ => Move::Double {
                card,
                first: Placement {
                    card: rng.random_range(0..hand_len),
                    letter,
                    pos,
                },
                second: Placement {
                    card: rng.random_range(0..hand_len),
                    letter,
                    pos: rng.random_range(0..=len + 1),
                },
            },
        };
        if rules.validate(pack, player, &candidate).is_ok() {
            return candidate;
        }
    }
    let discard = (0..rng.random_range(0..=2usize.min(rules.hand(player).len()))).collect();
    Move::Pass { discard }
}

/// Random games always end, never lose a card, and keep hands and Pot in range.
#[test]
fn random_games_keep_invariants() {
    let pack = ru_pack();
    for seed in 0..100 {
        let mut rng = ChaCha8Rng::seed_from_u64(seed);
        let players = 3 + (seed as usize % 4);
        let mut rules = Rules::new(&pack, players, None, seed);
        let total = card_total(&rules);
        assert_eq!(total, 120);
        let mut steps = 0;
        while !rules.is_finished() {
            if seed % 10 == 0 && steps == 40 {
                rules.forfeit(1);
            }
            let Some(player) = rules.acting_player() else {
                break;
            };
            let mv = random_move(&rules, &pack, &mut rng);
            rules.apply(&pack, player, mv).unwrap();
            assert_eq!(card_total(&rules), total, "seed {seed}, step {steps}");
            assert!((0..players).all(|p| rules.hand(p).len() <= HAND_SIZE));
            assert!(rules.pot() <= POT_CAP);
            steps += 1;
            assert!(steps < 5_000, "seed {seed} did not finish");
        }
    }
}
