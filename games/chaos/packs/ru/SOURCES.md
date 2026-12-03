# Russian pack (`ru`)

## Files
| File | Content |
| :--- | :--- |
| `pack.json` | Alphabet with card counts (100 letter cards), rare-letter bonus, minimum claim length, letter folding (`Ё` is played as `Е`) |
| `words.txt` | 16,013 common nouns, singular, nominative, lowercase, `ё` written as `е`. Generated, do not edit by hand. |
| `blocked.txt` | Words removed when the pack loads (obscenities and slurs). Edit freely. |

## Where the words come from
- **Word list and frequencies:** О. Н. Ляшевская, С. А. Шаров, *Частотный словарь современного русского языка (на материалах Национального корпуса русского языка)*. М.: Азбуковник, 2009. Electronic version: http://dict.ruslang.ru/freq.php (`Freq2011.zip` → `freqrnc2011.csv`). The authors ask to be cited when the resource is used.
- **Spoken-language filter:** OpenSubtitles 2018 word frequencies from https://github.com/hermitdave/FrequencyWords (`content/2018/ru/ru_full.txt`, CC BY-SA 4.0). Only used to decide whether a rare word is kept.
- **Grammar filter:** pymorphy3 with the OpenCorpora dictionary (CC BY-SA). Only used to drop plural-only nouns, names, places and abbreviations.

## Rebuilding
```bash
uv run tools/build_ru_nouns.py <folder with freqrnc2011.csv and ru_full.txt> packs/ru/words.txt
```
Run it from `games/chaos`. The rules and thresholds are documented at the top of the script.

## Letter counts
The counts follow letter frequency in `words.txt`, scaled to 100 cards with at least one card per letter. Two exceptions: `Ъ` has no card (0.03% of letters; play it with a WILD), and that card went to `Г`. The bonus letters `Щ`, `Ъ`, `Э`, `Ю` are the four rarest.
