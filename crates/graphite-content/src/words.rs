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

/// Common English words in sorted order, for choosing secrets.
#[must_use]
pub fn common_english_words() -> &'static [&'static str] {
    &ENGLISH_COMMON
}

/// Whether `phrase` (lowercase, NFC, one space) is a Vietnamese two-syllable word.
#[must_use]
pub fn is_vietnamese_pair(phrase: &str) -> bool {
    VIETNAMESE.contains(phrase)
}

#[cfg(test)]
mod tests {
    use super::{common_english_words, is_english_word, is_vietnamese_pair};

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
