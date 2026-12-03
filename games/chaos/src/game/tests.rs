use super::*;
use crate::pack::install_shipped_packs;

const T0: Timestamp = Timestamp::from_millis(1_000_000);
const MINUTE: Duration = Duration::from_secs(60);

fn seats(count: usize) -> Vec<String> {
    (1..=count).map(|i| format!("p{i}")).collect()
}

fn new_game(count: usize, settings: &ChaosSettings) -> ChaosState {
    install_shipped_packs();
    WordChaos::initial_state(&seats(count), settings, 42, T0)
}

fn acting_id(state: &ChaosState) -> String {
    let acting = state.rules.acting_player().expect("game is running");
    state.players[acting].clone()
}

/// Apply an action the way the server does: validate first.
fn act(state: &mut ChaosState, player_id: &str, action: Move, now: Timestamp) {
    WordChaos::validate(state, player_id, &action).expect("action should be legal");
    WordChaos::apply(state, player_id, action, now);
}

#[test]
fn settings_defaults_and_json() {
    let settings: ChaosSettings = serde_json::from_str("{}").unwrap();
    assert_eq!(settings, ChaosSettings::default());
    assert_eq!(settings.language, "ru");
    assert_eq!(settings.turn_seconds, Some(DEFAULT_TURN_SECONDS));
    let no_timer: ChaosSettings = serde_json::from_str(r#"{"turn_seconds": null}"#).unwrap();
    assert_eq!(no_timer.turn_seconds, None);
    assert!(serde_json::from_str::<ChaosSettings>(r#"{"bots": 2}"#).is_err());
}

#[test]
fn settings_validation() {
    install_shipped_packs();
    assert_eq!(
        WordChaos::validate_settings(&ChaosSettings::default()),
        Ok(())
    );
    let with = |language: &str, target: Option<i32>, turn_seconds: Option<u32>| ChaosSettings {
        language: language.into(),
        target,
        turn_seconds,
    };
    let err = WordChaos::validate_settings(&with("xx", None, None)).unwrap_err();
    assert!(err.contains("Unknown language"), "{err}");
    let err = WordChaos::validate_settings(&with("ru", Some(1), None)).unwrap_err();
    assert!(err.contains("target"), "{err}");
    let err = WordChaos::validate_settings(&with("ru", None, Some(5))).unwrap_err();
    assert!(err.contains("turn_seconds"), "{err}");
    assert_eq!(
        WordChaos::validate_settings(&with("ru", Some(50), None)),
        Ok(())
    );
}

#[test]
fn seating_is_shuffled_and_deterministic() {
    let settings = ChaosSettings::default();
    let state = new_game(6, &settings);
    let mut sorted = state.players.clone();
    sorted.sort();
    assert_eq!(sorted, seats(6));
    assert_ne!(state.players, seats(6), "seed 42 changes the order");
    assert_eq!(state, new_game(6, &settings));
    assert_eq!(state.rules.target(), 25, "5-6 players default to 25");
    assert_eq!(new_game(3, &settings).rules.target(), 30);
    let custom = ChaosSettings {
        target: Some(50),
        ..ChaosSettings::default()
    };
    assert_eq!(new_game(3, &custom).rules.target(), 50);
}

#[test]
fn views_hide_other_hands() {
    let state = new_game(4, &ChaosSettings::default());
    let first = state.players[0].clone();
    let view = WordChaos::player_view(&state, &first);
    assert_eq!(view.you, Some(0));
    assert_eq!(view.hand, state.rules.hand(0));
    assert!(view.your_turn);
    assert_eq!(view.players.len(), 4);
    assert!(view.players.iter().all(|p| p.hand_size == 7 && p.active));
    assert_eq!(view.deck_size, 120 - 4 * 7);
    assert_eq!(view.language_name, "Русский");
    assert_eq!(view.min_word_len, 4);
    assert_eq!(view.letters.len(), 32);
    assert_eq!(view.gridlock_passes, 3);
    assert_eq!(view.turn_deadline, Some(T0.saturating_add(MINUTE)));

    let second = WordChaos::player_view(&state, &state.players[1]);
    assert_eq!(second.hand, state.rules.hand(1));
    assert!(!second.your_turn);

    let outsider = WordChaos::player_view(&state, "p99");
    assert_eq!(outsider.you, None);
    assert!(outsider.hand.is_empty());
    assert!(!outsider.your_turn);

    // The JSON a player receives holds exactly one hand: their own.
    let json = serde_json::to_value(&view).unwrap();
    assert_eq!(json["hand"].as_array().map(Vec::len), Some(7));
    assert!(json["players"][1].get("hand").is_none());
}

#[test]
fn validation_messages() {
    let state = new_game(3, &ChaosSettings::default());
    let pass = Move::Pass { discard: vec![] };
    assert_eq!(
        WordChaos::validate(&state, &state.players[1], &pass),
        Err("Not your turn".to_string())
    );
    assert_eq!(
        WordChaos::validate(&state, "p99", &pass),
        Err("You are not in this game".to_string())
    );
    let action: Move = serde_json::from_str(r#"{"type": "claim"}"#).unwrap();
    assert_eq!(
        WordChaos::validate(&state, &state.players[0], &action),
        Err("You can't do that now".to_string())
    );
}

#[test]
fn actions_restart_the_timer() {
    let mut state = new_game(3, &ChaosSettings::default());
    let later = T0.saturating_add(Duration::from_secs(10));
    let first = acting_id(&state);
    act(&mut state, &first, Move::Pass { discard: vec![0] }, later);
    assert_ne!(acting_id(&state), first);
    assert_eq!(
        WordChaos::deadline(&state),
        Some(later.saturating_add(MINUTE))
    );
}

#[test]
fn deadline_passes_for_the_acting_player() {
    let mut state = new_game(3, &ChaosSettings::default());
    let due = WordChaos::deadline(&state).unwrap();
    let first = acting_id(&state);
    WordChaos::on_deadline(&mut state, due);
    assert_ne!(acting_id(&state), first);
    assert!(matches!(
        state.rules.log().last(),
        Some(Event::Passed { player: 0, .. })
    ));
    assert_eq!(
        WordChaos::deadline(&state),
        Some(due.saturating_add(MINUTE))
    );
}

#[test]
fn no_timer_when_disabled() {
    let settings = ChaosSettings {
        turn_seconds: None,
        ..ChaosSettings::default()
    };
    let mut state = new_game(3, &settings);
    assert_eq!(WordChaos::deadline(&state), None);
    let first = acting_id(&state);
    act(&mut state, &first, Move::Pass { discard: vec![] }, T0);
    assert_eq!(WordChaos::deadline(&state), None);
}

/// Everyone passes and discards two cards until the deck runs out: the game
/// ends with everyone tied on 0.
#[test]
fn full_game_by_passing() {
    let mut state = new_game(4, &ChaosSettings::default());
    let mut turns = 0;
    while WordChaos::outcome(&state).is_none() {
        let player = acting_id(&state);
        act(
            &mut state,
            &player,
            Move::Pass {
                discard: vec![0, 1],
            },
            T0,
        );
        turns += 1;
        assert!(turns < 100, "the game should end");
    }
    // 92 cards drawn two at a time, then one final turn each.
    assert_eq!(turns, 46 + 4);
    assert_eq!(WordChaos::deadline(&state), None);
    let Some(GameOutcome::Ranked(standings)) = WordChaos::outcome(&state) else {
        panic!("expected a ranked outcome");
    };
    assert_eq!(standings.len(), 4);
    assert!(standings.iter().all(|s| s.rank == 1 && s.score == Some(0)));
    let view = WordChaos::player_view(&state, &state.players[0]);
    assert_eq!(view.acting, None);
    assert!(!view.your_turn);
}

#[test]
fn forfeiting_the_acting_player_moves_on() {
    let mut state = new_game(4, &ChaosSettings::default());
    let first = acting_id(&state);
    let later = T0.saturating_add(Duration::from_secs(5));
    WordChaos::forfeit(&mut state, &first, later);
    assert_ne!(acting_id(&state), first);
    assert_eq!(
        WordChaos::deadline(&state),
        Some(later.saturating_add(MINUTE))
    );
    assert_eq!(
        WordChaos::validate(&state, &first, &Move::Pass { discard: vec![] }),
        Err("You have left this game".to_string())
    );

    // A player who is not acting leaves: the timer keeps running.
    let waiting = state.players[2].clone();
    WordChaos::forfeit(&mut state, &waiting, T0);
    assert_eq!(
        WordChaos::deadline(&state),
        Some(later.saturating_add(MINUTE))
    );
    assert!(WordChaos::outcome(&state).is_none());
    let view = WordChaos::player_view(&state, &first);
    assert!(!view.players[0].active);
    assert!(view.hand.is_empty());
}

#[test]
fn standings_rank_ties_and_put_leavers_last() {
    let mut state = new_game(4, &ChaosSettings::default());
    for (player, score) in [(0, 10), (1, 25), (2, 10), (3, 40)] {
        state.rules.set_score(player, score);
    }
    state.rules.forfeit(3);
    let ranked: Vec<(String, u32, Option<i64>)> = standings(&state)
        .into_iter()
        .map(|s| (s.player_id, s.rank, s.score))
        .collect();
    let id = |p: usize| state.players[p].clone();
    assert_eq!(
        ranked,
        vec![
            (id(1), 1, Some(25)),
            (id(0), 2, Some(10)),
            (id(2), 2, Some(10)),
            (id(3), 4, Some(40)),
        ]
    );
}
