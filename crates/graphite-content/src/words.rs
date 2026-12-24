//! Bundled Minigame lexicons (sources and licences in `data/words/README.md`).

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

fn lexicon(text: &'static str) -> HashSet<&'static str> {
    text.lines().collect()
}

static ENGLISH: LazyLock<HashSet<&str>> =
    LazyLock::new(|| lexicon(include_str!("../data/words/en_valid.txt")));
static ENGLISH_COMMON: LazyLock<Vec<&str>> = LazyLock::new(|| {
    include_str!("../data/words/en_common.txt")
        .lines()
        .collect()
});
static VIETNAMESE: LazyLock<HashSet<&str>> =
    LazyLock::new(|| lexicon(include_str!("../data/words/vi_two_syllable.txt")));

static VIETNAMESE_LIST: LazyLock<Vec<&str>> = LazyLock::new(|| {
    include_str!("../data/words/vi_two_syllable.txt")
        .lines()
        .collect()
});
static ENGLISH_BY_FIRST: LazyLock<HashMap<char, Vec<&str>>> = LazyLock::new(|| {
    let mut index: HashMap<char, Vec<&str>> = HashMap::new();
    for word in include_str!("../data/words/en_valid.txt").lines() {
        if let Some(first) = word.chars().next() {
            index.entry(first).or_default().push(word);
        }
    }
    index
});
static VIETNAMESE_BY_FIRST: LazyLock<HashMap<&str, Vec<&str>>> = LazyLock::new(|| {
    let mut index: HashMap<&str, Vec<&str>> = HashMap::new();
    for phrase in VIETNAMESE_LIST.iter().copied() {
        if let Some((first, _)) = phrase.split_once(' ') {
            index.entry(first).or_default().push(phrase);
        }
    }
    index
});

static ENGLISH_LIST: LazyLock<Vec<&str>> =
    LazyLock::new(|| include_str!("../data/words/en_valid.txt").lines().collect());

/// Builds every list and index of this module now instead of at first use.
pub fn prepare() {
    LazyLock::force(&ENGLISH);
    LazyLock::force(&ENGLISH_COMMON);
    LazyLock::force(&ENGLISH_LIST);
    LazyLock::force(&ENGLISH_BY_FIRST);
    LazyLock::force(&VIETNAMESE);
    LazyLock::force(&VIETNAMESE_BY_FIRST);
    let _ = wordle_solutions();
}

/// Every accepted English word, in sorted order.
#[must_use]
pub fn english_words() -> &'static [&'static str] {
    &ENGLISH_LIST
}

/// English words that start with `letter`.
#[must_use]
pub fn english_words_starting(letter: char) -> &'static [&'static str] {
    ENGLISH_BY_FIRST.get(&letter).map_or(&[], Vec::as_slice)
}

/// Vietnamese two-syllable words whose first syllable is `syllable`.
#[must_use]
pub fn vietnamese_words_starting(syllable: &str) -> &'static [&'static str] {
    VIETNAMESE_BY_FIRST.get(syllable).map_or(&[], Vec::as_slice)
}

/// Every Vietnamese two-syllable word, in sorted order.
#[must_use]
pub fn vietnamese_words() -> &'static [&'static str] {
    &VIETNAMESE_LIST
}

/// Whether `word` (lowercase) is an accepted English word.
#[must_use]
pub fn is_english_word(word: &str) -> bool {
    ENGLISH.contains(word)
}

/// Whether `word` (lowercase) is an ordinary dictionary word or a regular form of one. The dictionary
/// is the common-word list, which has no names or acronyms.
#[must_use]
pub fn is_plain_english_word(word: &str) -> bool {
    const FORMS: [(&str, &[&str]); 13] = [
        ("s", &[""]),
        ("ies", &["y"]),
        ("ed", &["", "e"]),
        ("ied", &["y"]),
        ("ing", &["", "e"]),
        ("er", &["", "e"]),
        ("est", &["", "e"]),
        ("ly", &[""]),
        ("ness", &[""]),
        ("ier", &["y"]),
        ("iest", &["y"]),
        ("ily", &["y"]),
        ("iness", &["y"]),
    ];
    let common = |base: &str| ENGLISH_COMMON.binary_search(&base).is_ok();
    if !is_english_word(word) {
        return false;
    }
    if common(word) {
        return true;
    }
    if let Some(stem) = word.strip_suffix("es")
        && ["s", "x", "z", "ch", "sh", "o"]
            .iter()
            .any(|end| stem.ends_with(end))
        && common(stem)
    {
        return true;
    }
    FORMS.iter().any(|(suffix, endings)| {
        word.strip_suffix(suffix).is_some_and(|stem| {
            let bytes = stem.as_bytes();
            // "running" comes from "run".
            let doubled = bytes.len() > 3
                && bytes[bytes.len() - 1] == bytes[bytes.len() - 2]
                && matches!(*suffix, "ed" | "ing" | "er" | "est")
                && common(&stem[..stem.len() - 1]);
            doubled || endings.iter().any(|end| common(&format!("{stem}{end}")))
        })
    })
}

/// Common English words in sorted order, for choosing secrets.
#[must_use]
pub fn common_english_words() -> &'static [&'static str] {
    &ENGLISH_COMMON
}

/// Five-letter answers for Wordle: common words without plain plurals, past forms and rude words.
#[must_use]
pub fn wordle_solutions() -> &'static [&'static str] {
    static SOLUTIONS: LazyLock<Vec<&str>> = LazyLock::new(|| {
        const RUDE: [&str; 6] = ["dicky", "enema", "filth", "honky", "queer", "sperm"];
        let common = |base: &str| ENGLISH_COMMON.binary_search(&base).is_ok();
        let form = |word: &str| {
            (word.ends_with('s')
                && !word.ends_with("ss")
                && (common(&word[..4]) || common(&word[..3])))
                || (word.ends_with("ed") && (common(&word[..4]) || common(&word[..3])))
        };
        ENGLISH_COMMON
            .iter()
            .copied()
            .filter(|word| word.len() == 5 && !RUDE.contains(word) && !form(word))
            .collect()
    });
    &SOLUTIONS
}

/// Whether `phrase` (lowercase, NFC, one space) is a Vietnamese two-syllable word.
#[must_use]
pub fn is_vietnamese_pair(phrase: &str) -> bool {
    VIETNAMESE.contains(phrase)
}

#[cfg(test)]
mod tests {
    #[test]
    fn wordle_answers_leave_out_plain_forms() {
        let words = super::wordle_solutions();
        assert!(words.len() > 2_500);
        assert!(words.contains(&"crane") && words.contains(&"chess"));
        for word in ["books", "baked", "sperm"] {
            assert!(!words.contains(&word), "{word}");
        }
    }

    #[test]
    fn names_and_acronyms_are_not_plain_words() {
        for word in [
            "crane", "cranes", "running", "boxes", "happier", "happily", "tried", "kindness",
        ] {
            assert!(is_plain_english_word(word), "{word}");
        }
        for word in ["london", "nasa", "fbi", "aaa", "james", "zzqxj"] {
            assert!(!is_plain_english_word(word), "{word}");
        }
    }

    use super::{common_english_words, is_english_word, is_plain_english_word, is_vietnamese_pair};

    #[test]
    fn lexicons_accept_words_and_reject_names_and_noise() {
        assert!(is_english_word("crane") && is_english_word("graphite"));
        assert!(!is_english_word("Crane") && !is_english_word("zzqxj"));
        assert!(is_vietnamese_pair("hòa bình") && is_vietnamese_pair("hoà bình"));
        assert!(!is_vietnamese_pair("Hà Nội") && !is_vietnamese_pair("hoa"));
    }

    #[test]
    fn secrets_are_common_valid_words() {
        let common = common_english_words();
        assert!(common.len() > 30_000);
        assert!(common.iter().all(|word| is_english_word(word)));
        assert!(common.iter().filter(|word| word.len() == 5).count() > 3_000);
    }
}
