# /// script
# requires-python = ">=3.9"
# dependencies = ["pymorphy3", "pymorphy3-dicts-ru"]
# ///
"""Rebuild `packs/ru/words.txt`: common Russian nouns, singular, nominative.

Inputs (download them into one folder, see `packs/ru/SOURCES.md`):
  freqrnc2011.csv  Lyashevskaya & Sharoff frequency dictionary (Russian National Corpus).
  ru_full.txt      OpenSubtitles 2018 word frequencies (hermitdave/FrequencyWords).

A word is kept when all of these hold:
  1. The frequency dictionary lists it as a common noun (PoS "s", not "s.PROP").
  2. It has only Cyrillic letters (no hyphens, spaces or digits).
  3. The morphological analyzer can read it as a singular nominative noun that
     is not a name, surname, place, organization, abbreviation or plural-only noun.
  4. It is not rare: at least MIN_IPM uses per million words in the corpus, or at
     least LOW_IPM and also seen SUBTITLE_MIN_COUNT times in film subtitles
     (this drops bookish and technical words that nobody says out loud).

`ё` is written as `е`. Offensive words are removed at load time by `blocked.txt`,
not here, so they can be edited without a rebuild.

Usage: uv run tools/build_ru_nouns.py DATA_DIR packs/ru/words.txt
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

try:
    import pymorphy3 as pymorphy
except ImportError:  # Older Pythons only have pymorphy2; the API is the same.
    import pymorphy2 as pymorphy  # type: ignore[no-redef]

MIN_IPM = 2.0
LOW_IPM = 0.5
SUBTITLE_MIN_COUNT = 5

EXCLUDED_GRAMMEMES = frozenset(
    {"Name", "Surn", "Patr", "Geox", "Orgn", "Trad", "Abbr", "Init", "Erro", "Dist", "Pltm"}
)
CYRILLIC = re.compile(r"^[а-яё]+$")


def fold(word: str) -> str:
    return word.lower().replace("ё", "е")


def is_singular_noun(morph: pymorphy.MorphAnalyzer, lemma: str) -> bool:
    # The lemma's own normal form is not compared: the analyzer maps some
    # lemmas to variants (`счастье` -> `счастие`, `супруга` -> `супруг`).
    for parse in morph.parse(lemma):
        grammemes = parse.tag.grammemes
        if parse.tag.POS != "NOUN" or EXCLUDED_GRAMMEMES & grammemes:
            continue
        if "sing" in grammemes and "nomn" in grammemes:
            return True
    return False


def subtitle_counts(path: Path) -> dict[str, int]:
    counts: dict[str, int] = {}
    with path.open(encoding="utf-8") as lines:
        for line in lines:
            word, _, count = line.rstrip("\n").partition(" ")
            if CYRILLIC.match(word):
                key = fold(word)
                counts[key] = counts.get(key, 0) + int(count)
    return counts


def build(data_dir: Path) -> list[str]:
    morph = pymorphy.MorphAnalyzer()
    subtitles = subtitle_counts(data_dir / "ru_full.txt")
    kept: set[str] = set()
    rows = (data_dir / "freqrnc2011.csv").read_text(encoding="utf-8").splitlines()[1:]
    for row in rows:
        lemma, pos, ipm_text = row.split("\t")[:3]
        if pos != "s" or not CYRILLIC.match(lemma):
            continue
        ipm = float(ipm_text)
        word = fold(lemma)
        common = ipm >= MIN_IPM or (ipm >= LOW_IPM and subtitles.get(word, 0) >= SUBTITLE_MIN_COUNT)
        if common and is_singular_noun(morph, lemma):
            kept.add(word)
    return sorted(kept)


def main() -> None:
    if len(sys.argv) != 3:
        sys.exit("usage: build_ru_nouns.py DATA_DIR OUT_FILE")
    words = build(Path(sys.argv[1]))
    Path(sys.argv[2]).write_text("\n".join(words) + "\n", encoding="utf-8")
    print(f"{len(words)} words written to {sys.argv[2]}")


if __name__ == "__main__":
    main()
