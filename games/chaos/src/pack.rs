//! Language packs: the alphabet, letter cards and word list a room plays with.
//!
//! A pack is a folder with three files:
//! - `pack.json`: id, display name, minimum claim length, card count per
//!   letter, bonus letters and letter folding (see [`LanguagePack::parse`]).
//! - `words.txt`: one word per line, in any case.
//! - `blocked.txt` (optional): words to remove from `words.txt`.
//!
//! Words and letters are stored uppercase and folded (for example `Ё` becomes
//! `Е`), so `ёлка`, `ЕЛКА` and `Ёлка` are the same word.
//!
//! The `Game` trait has no `self`, so the server cannot hand a pack to the game
//! directly. Instead, the server calls [`install_packs`] once at startup, and
//! the game looks packs up by id with [`language_pack`].

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::OnceLock,
};

use serde::Deserialize;
use thiserror::Error;

/// The language a room uses when its settings do not name one.
pub const DEFAULT_LANGUAGE: &str = "ru";

/// Why a language pack could not be loaded or installed.
#[derive(Debug, Error)]
pub enum PackError {
    /// A pack file or folder could not be read.
    #[error("cannot read {path}: {source}")]
    Io {
        /// The file or folder that failed.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: io::Error,
    },
    /// `pack.json` is not valid JSON or has missing or unknown fields.
    #[error("invalid pack.json: {0}")]
    Json(#[from] serde_json::Error),
    /// The pack's content breaks a rule (bad letter, empty word list, ...).
    #[error("invalid pack {id:?}: {reason}")]
    Invalid {
        /// The pack id from `pack.json` (may be empty if that is the problem).
        id: String,
        /// What is wrong.
        reason: String,
    },
    /// Two packs share an id.
    #[error("two language packs have the id {0:?}")]
    DuplicateId(String),
    /// The packs folder holds no pack.
    #[error("no language packs found in {0}")]
    NoPacks(PathBuf),
    /// [`install_packs`] or [`install`] was already called in this process.
    #[error("language packs are already installed")]
    AlreadyInstalled,
}

/// `pack.json` as written on disk.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PackMeta {
    id: String,
    name: String,
    min_word_len: usize,
    letters: BTreeMap<String, u32>,
    #[serde(default)]
    bonus_letters: Vec<String>,
    #[serde(default)]
    fold: BTreeMap<String, String>,
}

/// An alphabet with its letter cards, and the words that can be claimed.
#[derive(Debug)]
pub struct LanguagePack {
    id: String,
    name: String,
    min_word_len: usize,
    /// Every letter of the alphabet, with its number of cards (may be 0: such
    /// a letter can only be played with a WILD).
    letters: BTreeMap<char, u32>,
    bonus_letters: BTreeSet<char>,
    /// Letters that are played as another letter, such as `Ё` -> `Е`.
    fold: BTreeMap<char, char>,
    /// Normalized words of at least `min_word_len` letters.
    words: HashSet<String>,
}

impl LanguagePack {
    /// Build a pack from the text of its three files.
    ///
    /// `meta_json` is the content of `pack.json`:
    ///
    /// ```json
    /// {
    ///   "id": "ru",                       // lowercase ASCII letters, digits, '-'
    ///   "name": "Русский",                // shown to players
    ///   "min_word_len": 4,                // shortest word that can be claimed (2+)
    ///   "letters": { "А": 10, "Ъ": 0 },   // every uppercase letter: card count
    ///   "bonus_letters": ["Щ"],           // +1 point each in a claimed word
    ///   "fold": { "Ё": "Е" }              // optional: letters played as another
    /// }
    /// ```
    ///
    /// `words` and `blocked` hold one word per line; blank lines are ignored.
    /// Words shorter than `min_word_len` are dropped, since they can never be
    /// claimed.
    ///
    /// # Errors
    /// Returns [`PackError::Json`] if `meta_json` does not parse, or
    /// [`PackError::Invalid`] if a letter is not a single uppercase character,
    /// the alphabet has no cards, a bonus or fold letter is not in the
    /// alphabet, a word uses a letter outside the alphabet, or no word is left.
    ///
    /// # Examples
    /// ```
    /// # use turn_game_chaos::pack::{LanguagePack, PackError};
    /// # fn main() -> Result<(), PackError> {
    /// let meta = r#"{"id": "mini", "name": "Mini", "min_word_len": 3,
    ///                "letters": {"A": 2, "B": 1, "T": 1}, "bonus_letters": ["B"]}"#;
    /// let pack = LanguagePack::parse(meta, "bat\ntab\nat\n", "tab")?;
    /// assert!(pack.contains("BAT"));
    /// assert!(!pack.contains("tab")); // blocked
    /// assert!(!pack.contains("at"));  // shorter than min_word_len
    /// assert_eq!(pack.letter_cards(), 4);
    /// # Ok(())
    /// # }
    /// ```
    pub fn parse(meta_json: &str, words: &str, blocked: &str) -> Result<Self, PackError> {
        let meta: PackMeta = serde_json::from_str(meta_json)?;
        let invalid = |reason: String| PackError::Invalid {
            id: meta.id.clone(),
            reason,
        };

        let id_ok = !meta.id.is_empty()
            && meta
                .id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !id_ok {
            return Err(invalid(
                "id must be lowercase ASCII letters, digits or '-'".into(),
            ));
        }
        if meta.name.trim().is_empty() {
            return Err(invalid("name must not be empty".into()));
        }
        if meta.min_word_len < 2 {
            return Err(invalid("min_word_len must be at least 2".into()));
        }

        let mut letters = BTreeMap::new();
        for (key, &count) in &meta.letters {
            let letter = single_char(key)
                .filter(|c| c.is_alphabetic() && uppercase(*c) == Some(*c))
                .ok_or_else(|| invalid(format!("letter {key:?} is not one uppercase letter")))?;
            letters.insert(letter, count);
        }
        if letters.values().all(|&count| count == 0) {
            return Err(invalid("the alphabet has no letter cards".into()));
        }

        let in_alphabet = |key: &str, what: &str| {
            single_char(key)
                .filter(|c| letters.contains_key(c))
                .ok_or_else(|| invalid(format!("{what} {key:?} is not a letter of the alphabet")))
        };
        let bonus_letters = meta
            .bonus_letters
            .iter()
            .map(|key| in_alphabet(key, "bonus letter"))
            .collect::<Result<BTreeSet<_>, _>>()?;
        let mut fold = BTreeMap::new();
        for (from, to) in &meta.fold {
            let from_letter = single_char(from)
                .filter(|c| !letters.contains_key(c))
                .ok_or_else(|| {
                    invalid(format!(
                        "fold source {from:?} must be one letter outside the alphabet"
                    ))
                })?;
            fold.insert(from_letter, in_alphabet(to, "fold target")?);
        }

        let mut pack = Self {
            id: meta.id.clone(),
            name: meta.name.trim().to_string(),
            min_word_len: meta.min_word_len,
            letters,
            bonus_letters,
            fold,
            words: HashSet::new(),
        };
        let blocked = pack.read_word_lines(blocked, "blocked.txt")?;
        let words = pack.read_word_lines(words, "words.txt")?;
        pack.words = words
            .into_iter()
            .filter(|word| word.chars().count() >= pack.min_word_len && !blocked.contains(word))
            .collect();
        if pack.words.is_empty() {
            return Err(invalid("no words left after filtering".into()));
        }
        Ok(pack)
    }

    /// Load a pack from a folder holding `pack.json`, `words.txt` and,
    /// optionally, `blocked.txt`.
    ///
    /// # Errors
    /// Returns [`PackError::Io`] if a required file cannot be read, or any
    /// error of [`LanguagePack::parse`].
    ///
    /// # Examples
    /// ```
    /// # use turn_game_chaos::pack::{LanguagePack, PackError};
    /// # fn main() -> Result<(), PackError> {
    /// let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("packs/ru");
    /// let pack = LanguagePack::load(&dir)?;
    /// assert_eq!(pack.id(), "ru");
    /// # Ok(())
    /// # }
    /// ```
    pub fn load(dir: &Path) -> Result<Self, PackError> {
        let read = |name: &str| {
            let path = dir.join(name);
            fs::read_to_string(&path).map_err(|source| PackError::Io { path, source })
        };
        let meta = read("pack.json")?;
        let words = read("words.txt")?;
        let blocked = match read("blocked.txt") {
            Ok(text) => text,
            Err(PackError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
                String::new()
            }
            Err(err) => return Err(err),
        };
        Self::parse(&meta, &words, &blocked)
    }

    /// The pack id that room settings refer to, such as `"ru"`.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The name shown to players, such as `"Русский"`.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The shortest word that can be claimed.
    pub fn min_word_len(&self) -> usize {
        self.min_word_len
    }

    /// Number of words that can be claimed.
    pub fn word_count(&self) -> usize {
        self.words.len()
    }

    /// Every letter of the alphabet with its number of cards, in alphabet
    /// (Unicode) order. A letter with 0 cards can only be played with a WILD.
    pub fn letter_counts(&self) -> impl Iterator<Item = (char, u32)> + '_ {
        self.letters.iter().map(|(&letter, &count)| (letter, count))
    }

    /// Total number of letter cards in the deck.
    pub fn letter_cards(&self) -> u32 {
        self.letters.values().sum()
    }

    /// True if `letter` (already normalized) scores a bonus point.
    pub fn is_bonus(&self, letter: char) -> bool {
        self.bonus_letters.contains(&letter)
    }

    /// Turn user input into a letter of the alphabet: uppercase it and apply
    /// folding. Returns `None` if it is not a letter of this alphabet.
    ///
    /// # Examples
    /// ```
    /// # use turn_game_chaos::pack::LanguagePack;
    /// # let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("packs/ru");
    /// # let pack = LanguagePack::load(&dir).expect("the shipped pack is valid");
    /// assert_eq!(pack.normalize_letter('ё'), Some('Е'));
    /// assert_eq!(pack.normalize_letter('q'), None);
    /// ```
    pub fn normalize_letter(&self, letter: char) -> Option<char> {
        let upper = uppercase(letter)?;
        let folded = self.fold.get(&upper).copied().unwrap_or(upper);
        self.letters.contains_key(&folded).then_some(folded)
    }

    /// Normalize every letter of `word`; `None` if any letter is not in the
    /// alphabet.
    pub fn normalize_word(&self, word: &str) -> Option<String> {
        word.chars().map(|c| self.normalize_letter(c)).collect()
    }

    /// True if `word`, in any case and spelling that folds to it, can be
    /// claimed: it is in the word list and at least `min_word_len` long.
    ///
    /// # Examples
    /// ```
    /// # use turn_game_chaos::pack::LanguagePack;
    /// # let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("packs/ru");
    /// # let pack = LanguagePack::load(&dir).expect("the shipped pack is valid");
    /// assert!(pack.contains("Ёлка"));
    /// assert!(!pack.contains("ножницы")); // plural only
    /// ```
    pub fn contains(&self, word: &str) -> bool {
        self.normalize_word(word)
            .is_some_and(|normalized| self.words.contains(&normalized))
    }

    /// Normalize each non-blank line of `text`; `file` names it in errors.
    fn read_word_lines(&self, text: &str, file: &str) -> Result<HashSet<String>, PackError> {
        text.lines()
            .enumerate()
            .map(|(index, line)| (index, line.trim()))
            .filter(|(_, line)| !line.is_empty())
            .map(|(index, line)| {
                self.normalize_word(line).ok_or_else(|| PackError::Invalid {
                    id: self.id.clone(),
                    reason: format!(
                        "{file} line {}: {line:?} uses a letter outside the alphabet",
                        index + 1
                    ),
                })
            })
            .collect()
    }
}

/// The only character of `text`, if it has exactly one.
fn single_char(text: &str) -> Option<char> {
    let mut chars = text.chars();
    // `(Some, None)` means exactly one character.
    match (chars.next(), chars.next()) {
        (Some(c), None) => Some(c),
        _ => None,
    }
}

/// The uppercase form of `c`, if it is a single character (`ß` is not: it
/// becomes `SS`).
fn uppercase(c: char) -> Option<char> {
    let mut upper = c.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(u), None) => Some(u),
        _ => None,
    }
}

/// Installed packs by id. `OnceLock` is a thread-safe cell written once, so
/// lookups afterwards need no locking and can hand out `&'static` references.
static PACKS: OnceLock<BTreeMap<String, LanguagePack>> = OnceLock::new();

/// Install `packs` for the rest of the process, so [`language_pack`] can find
/// them. Call once, before any room is created or reloaded.
///
/// # Errors
/// Returns [`PackError::DuplicateId`] if two packs share an id, or
/// [`PackError::AlreadyInstalled`] if packs were installed before.
pub fn install(packs: Vec<LanguagePack>) -> Result<(), PackError> {
    let mut by_id = BTreeMap::new();
    for pack in packs {
        if by_id.contains_key(&pack.id) {
            return Err(PackError::DuplicateId(pack.id));
        }
        by_id.insert(pack.id.clone(), pack);
    }
    PACKS.set(by_id).map_err(|_| PackError::AlreadyInstalled)
}

/// Load every pack in `dir` (each subfolder holding a `pack.json`) and
/// [`install`] them. Returns the installed ids, sorted.
///
/// # Errors
/// Returns [`PackError::Io`] if `dir` cannot be read, [`PackError::NoPacks`]
/// if it holds no pack, or any error of [`LanguagePack::load`] and [`install`].
///
/// # Examples
/// ```no_run
/// # fn main() -> Result<(), turn_game_chaos::pack::PackError> {
/// let ids = turn_game_chaos::pack::install_packs(std::path::Path::new("games/chaos/packs"))?;
/// assert!(ids.contains(&"ru".to_string()));
/// # Ok(())
/// # }
/// ```
pub fn install_packs(dir: &Path) -> Result<Vec<String>, PackError> {
    let io_error = |source| PackError::Io {
        path: dir.to_path_buf(),
        source,
    };
    let mut packs = Vec::new();
    for entry in fs::read_dir(dir).map_err(io_error)? {
        let path = entry.map_err(io_error)?.path();
        if path.join("pack.json").is_file() {
            packs.push(LanguagePack::load(&path)?);
        }
    }
    if packs.is_empty() {
        return Err(PackError::NoPacks(dir.to_path_buf()));
    }
    let mut ids: Vec<String> = packs.iter().map(|pack| pack.id.clone()).collect();
    ids.sort();
    install(packs)?;
    Ok(ids)
}

/// The installed pack with this id, if any.
pub fn language_pack(id: &str) -> Option<&'static LanguagePack> {
    PACKS.get()?.get(id)
}

/// Install the packs shipped in `packs/`, for tests in any module. Tests run
/// in parallel in one process, so whichever calls this first installs them.
#[cfg(test)]
pub(crate) fn install_shipped_packs() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("packs");
        assert_eq!(install_packs(&dir).unwrap(), vec!["ru".to_string()]);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const META: &str = r#"{"id": "mini", "name": "Mini", "min_word_len": 3,
        "letters": {"A": 2, "B": 1, "T": 1, "Z": 0},
        "bonus_letters": ["Z"], "fold": {"Á": "A"}}"#;

    fn with_meta(replace: &str, with: &str) -> String {
        META.replace(replace, with)
    }

    fn reason(err: PackError) -> String {
        match err {
            PackError::Invalid { reason, .. } => reason,
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    #[test]
    fn normalizes_case_and_folding() {
        let pack = LanguagePack::parse(META, "Bat\nzat\n", "").unwrap();
        assert!(pack.contains("bát"));
        assert!(pack.contains("ZAT"));
        assert_eq!(pack.normalize_letter('á'), Some('A'));
        assert_eq!(pack.normalize_letter('Á'), Some('A'));
        assert_eq!(pack.normalize_letter('c'), None);
        assert_eq!(pack.normalize_word("tab"), Some("TAB".into()));
        assert_eq!(pack.normalize_word("cab"), None);
        assert!(!pack.contains("cab"));
    }

    #[test]
    fn drops_short_blocked_and_blank_lines() {
        let pack = LanguagePack::parse(META, "at\n\n  bat  \ntab\n", "TAB").unwrap();
        assert_eq!(pack.word_count(), 1);
        assert!(pack.contains("bat"));
        assert!(!pack.contains("at"));
        assert!(!pack.contains("tab"));
    }

    #[test]
    fn zero_card_letters_are_still_in_the_alphabet() {
        let pack = LanguagePack::parse(META, "zat", "").unwrap();
        assert_eq!(pack.letter_cards(), 4);
        assert_eq!(pack.normalize_letter('z'), Some('Z'));
        assert!(pack.is_bonus('Z'));
        assert!(!pack.is_bonus('A'));
    }

    #[test]
    fn rejects_bad_metadata() {
        let cases = [
            (
                with_meta(r#""id": "mini""#, r#""id": "Mini""#),
                "id must be",
            ),
            (
                with_meta(r#""name": "Mini""#, r#""name": " ""#),
                "name must not",
            ),
            (
                with_meta(r#""min_word_len": 3"#, r#""min_word_len": 1"#),
                "min_word_len",
            ),
            (
                with_meta(r#""A": 2"#, r#""AB": 2"#),
                "not one uppercase letter",
            ),
            (
                with_meta(r#""A": 2"#, r#""a": 2"#),
                "not one uppercase letter",
            ),
            (
                with_meta(r#""bonus_letters": ["Z"]"#, r#""bonus_letters": ["Q"]"#),
                "bonus letter",
            ),
            (with_meta(r#"{"Á": "A"}"#, r#"{"Á": "Q"}"#), "fold target"),
            (with_meta(r#"{"Á": "A"}"#, r#"{"B": "A"}"#), "fold source"),
            (
                with_meta(r#""A": 2, "B": 1, "T": 1"#, r#""A": 0, "B": 0, "T": 0"#),
                "no letter cards",
            ),
        ];
        for (meta, expected) in cases {
            let err = LanguagePack::parse(&meta, "bat", "").unwrap_err();
            let message = reason(err);
            assert!(
                message.contains(expected),
                "{message:?} should mention {expected:?}"
            );
        }
    }

    #[test]
    fn rejects_unknown_fields_and_bad_words() {
        let unknown = with_meta(r#""name": "Mini","#, r#""name": "Mini", "extra": 1,"#);
        assert!(matches!(
            LanguagePack::parse(&unknown, "bat", ""),
            Err(PackError::Json(_))
        ));
        let bad_word = reason(LanguagePack::parse(META, "bat\ncat\n", "").unwrap_err());
        assert!(bad_word.contains("words.txt line 2"), "{bad_word}");
        let bad_blocked = reason(LanguagePack::parse(META, "bat", "x").unwrap_err());
        assert!(bad_blocked.contains("blocked.txt line 1"), "{bad_blocked}");
        let empty = reason(LanguagePack::parse(META, "at\n", "").unwrap_err());
        assert!(empty.contains("no words"), "{empty}");
    }

    #[test]
    fn install_rejects_duplicates() {
        let packs = vec![
            LanguagePack::parse(META, "bat", "").unwrap(),
            LanguagePack::parse(META, "tab", "").unwrap(),
        ];
        assert!(matches!(install(packs), Err(PackError::DuplicateId(id)) if id == "mini"));
    }

    /// The pack shipped in `packs/ru` loads and has the expected shape.
    #[test]
    fn shipped_russian_pack() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("packs/ru");
        let pack = LanguagePack::load(&dir).unwrap();
        assert_eq!(pack.id(), DEFAULT_LANGUAGE);
        assert_eq!(pack.min_word_len(), 4);
        assert_eq!(pack.letter_cards(), 100);
        assert_eq!(pack.letter_counts().count(), 32);
        assert!(pack.word_count() > 15_000, "{}", pack.word_count());
        for word in ["кошка", "ёлка", "ЕЖИК", "счастье", "подъезд", "щука"]
        {
            assert!(pack.contains(word), "{word} should be a word");
        }
        // Plural-only, proper noun, too short, blocked.
        for word in ["ножницы", "москва", "кот", "жопа"] {
            assert!(!pack.contains(word), "{word} should not be a word");
        }
        assert_eq!(pack.normalize_letter('ъ'), Some('Ъ'));
        assert!(pack.is_bonus('Ъ'));
    }

    #[test]
    fn install_and_look_up_shipped_packs() {
        install_shipped_packs();
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("packs");
        assert_eq!(language_pack("ru").map(LanguagePack::name), Some("Русский"));
        assert!(language_pack("en").is_none());
        assert!(matches!(
            install_packs(&dir),
            Err(PackError::AlreadyInstalled)
        ));
    }
}
