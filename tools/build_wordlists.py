"""Builds the bundled Minigame lexicons from the sources listed in data/words/README.md.

Usage: python -I tools/build_wordlists.py <source-directory> <output-directory>
"""

import json
import re
import sys
import unicodedata
import zipfile
from pathlib import Path

VI_LETTERS = "aàảãáạăằẳẵắặâầẩẫấậbcdđeèẻẽéẹêềểễếệghiìỉĩíịklmnoòỏõóọôồổỗốộơờởỡớợpqrstuùủũúụưừửữứựvxyỳỷỹýỵ"
VI_SYLLABLE = re.compile(f"[{unicodedata.normalize('NFC', VI_LETTERS)}]{{1,7}}")
EN_WORD = re.compile("[a-z]{2,30}")
OFFENSIVE_TAGS = {"vulgar", "offensive", "slur", "derogatory"}


def nfc(text):
    return unicodedata.normalize("NFC", text)


def vi_pair(text):
    """A lowercase two-syllable entry, or None (proper nouns and acronyms carry capitals)."""
    parts = nfc(text).split(" ")
    if len(parts) == 2 and all(VI_SYLLABLE.fullmatch(part) for part in parts):
        return " ".join(parts)
    return None


def tone_variants(entry):
    """Both accepted tone placements of open oa/oe/uy syllables (hòa and hoà)."""
    swaps = []
    for first, second in (("o", "a"), ("o", "e"), ("u", "y")):
        for tone in "̣̀̉̃́":
            old, new = nfc(first + tone) + second, first + nfc(second + tone)
            swaps += [(old, new), (new, old)]
    parts = entry.split(" ")
    for index, part in enumerate(parts):
        for old, new in swaps:
            # "quý" is not a variant of "qúy".
            if part.endswith(old) and not (old[0] != "o" and part[: -len(old)].endswith("q")):
                changed = parts.copy()
                changed[index] = part[: -len(old)] + new
                yield " ".join(changed)


def vietnamese(source):
    words, offensive = set(), set()
    for line in (source / "Viet74K.txt").read_text(encoding="utf-8-sig").splitlines():
        words.add(vi_pair(line.strip()))
    for name in ("hongocduc.txt", "wiktionary.txt"):
        for line in (source / name).read_text(encoding="utf-8").splitlines():
            words.add(vi_pair(json.loads(line)["text"]))
    with open(source / "kaikki-vi.jsonl", encoding="utf-8") as lines:
        for line in lines:
            entry = json.loads(line)
            pair = vi_pair(entry.get("word", ""))
            if pair is None or entry.get("lang_code") != "vi" or entry.get("pos") == "name":
                continue
            senses = entry.get("senses", [])
            flagged = [OFFENSIVE_TAGS & set(sense.get("tags", [])) for sense in senses]
            # Only words whose every sense is offensive are dropped.
            (offensive if senses and all(flagged) else words).add(pair)
    words.discard(None)
    words |= {variant for word in words for variant in tone_variants(word)}
    offensive |= {variant for word in offensive for variant in tone_variants(word)}
    return words - offensive


def english(source):
    blocked = set((source / "ldnoobw-en.txt").read_text(encoding="utf-8").split())
    with zipfile.ZipFile(source / "12dicts.zip") as archive:
        def listed(name):
            text = archive.read(name).decode("latin-1")
            return {line.strip() for line in text.splitlines()}

        common = listed("American/2of12.txt")
        broad = listed("International/3of6game.txt") | listed("International/2of4brif.txt")
    alpha = set((source / "words_alpha.txt").read_text(encoding="utf-8").split())

    def clean(words):
        return {word for word in words if EN_WORD.fullmatch(word)} - blocked

    answers = {word for word in clean(common) if 3 <= len(word) <= 12}
    return clean(alpha | common | broad), answers


def write(path, words):
    path.write_bytes("".join(f"{word}\n" for word in sorted(words)).encode("utf-8"))
    print(path.name, len(words))


def main():
    source, output = Path(sys.argv[1]), Path(sys.argv[2])
    output.mkdir(parents=True, exist_ok=True)
    valid, answers = english(source)
    write(output / "en_valid.txt", valid)
    write(output / "en_common.txt", answers)
    write(output / "vi_two_syllable.txt", vietnamese(source))


if __name__ == "__main__":
    main()
