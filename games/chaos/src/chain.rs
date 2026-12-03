//! Helpers for the Chain: the shared row of letters.

/// True if `word` can be made from `chain` by inserting letters only, that is,
/// `chain` appears in `word` in order, possibly with gaps (Prove It, rule 4.3).
///
/// # Examples
/// ```
/// # use turn_game_chaos::chain::reachable_by_inserting;
/// let chain: Vec<char> = "КШК".chars().collect();
/// assert!(reachable_by_inserting(&chain, "КОШКА"));
/// assert!(!reachable_by_inserting(&chain, "ШКОЛА")); // no Ш after the first К
/// ```
pub fn reachable_by_inserting(chain: &[char], word: &str) -> bool {
    let mut needed = chain.iter().peekable();
    for letter in word.chars() {
        // `next_if` consumes the next needed letter only when it matches.
        needed.next_if(|&&want| want == letter);
    }
    needed.peek().is_none()
}

/// The Chain as a string, for word lookups and the move log.
pub fn to_word(chain: &[char]) -> String {
    chain.iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chars(text: &str) -> Vec<char> {
        text.chars().collect()
    }

    #[test]
    fn subsequence_cases() {
        assert!(reachable_by_inserting(&[], "ДОМ"));
        assert!(reachable_by_inserting(&chars("ДОМ"), "ДОМ"));
        assert!(reachable_by_inserting(&chars("ДМ"), "ДОМИК"));
        assert!(!reachable_by_inserting(&chars("МД"), "ДОМИК"));
        assert!(!reachable_by_inserting(&chars("ДОМА"), "ДОМ"));
        assert!(reachable_by_inserting(&chars("ОО"), "МОЛОКО"));
    }

    #[test]
    fn joins_letters() {
        assert_eq!(to_word(&chars("ЕЛКА")), "ЕЛКА");
    }
}
