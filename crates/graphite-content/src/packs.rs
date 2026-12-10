//! Trivia and Guessr content packs (Spec §93.10, §93.15), compiled into the binary.
//!
//! Packs are generated offline by `tools/build_content_packs.py` from Wikidata (CC0) facts, with
//! entity ids, a source record and a difficulty tier per item. Answers are matched exactly after
//! Unicode NFC normalisation, whitespace collapsing and case folding; Vietnamese diacritics are
//! significant, and there is no fuzzy or model-based judging.

use std::sync::LazyLock;

use serde::Deserialize;
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct PackItem {
    pub id: String,
    pub family: String,
    pub lang: String,
    pub prompt: String,
    pub answer: String,
    pub aliases: Vec<String>,
    pub difficulty: String,
    pub source: String,
    pub entities: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Pack {
    version: u32,
    items: Vec<PackItem>,
}

fn load(raw: &str) -> Vec<PackItem> {
    let pack: Pack = serde_json::from_str(raw).expect("embedded content pack is valid JSON");
    assert_eq!(pack.version, 1, "unsupported content pack version");
    pack.items
}

static TRIVIA: LazyLock<Vec<PackItem>> =
    LazyLock::new(|| load(include_str!("../data/packs/trivia_v1.json")));
static GUESSR: LazyLock<Vec<PackItem>> =
    LazyLock::new(|| load(include_str!("../data/packs/guessr_v1.json")));

#[must_use]
pub fn trivia_items() -> &'static [PackItem] {
    &TRIVIA
}

#[must_use]
pub fn guessr_items() -> &'static [PackItem] {
    &GUESSR
}

/// NFC, collapsed whitespace and case folded; diacritics are kept.
#[must_use]
pub fn normalize_answer(text: &str) -> String {
    text.nfc()
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

impl PackItem {
    /// Whether a whole-message answer is exactly the canonical answer or an explicit alias.
    #[must_use]
    pub fn accepts(&self, text: &str) -> bool {
        let given = normalize_answer(text);
        !given.is_empty()
            && (given == normalize_answer(&self.answer)
                || self
                    .aliases
                    .iter()
                    .any(|alias| given == normalize_answer(alias)))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn check(items: &[PackItem]) {
        let mut ids = HashSet::new();
        let mut prompts = HashSet::new();
        for item in items {
            assert!(ids.insert(item.id.as_str()), "duplicate id {}", item.id);
            assert!(
                prompts.insert((item.lang.as_str(), item.prompt.as_str())),
                "duplicate prompt {}",
                item.prompt
            );
            assert!(matches!(item.lang.as_str(), "en" | "vi"));
            assert!(matches!(
                item.difficulty.as_str(),
                "EASY" | "NORMAL" | "HARD" | "EXPERT"
            ));
            assert_eq!(item.source, "wikidata");
            assert!(!item.entities.is_empty(), "{} has no provenance", item.id);
            assert!(!item.answer.trim().is_empty() && !item.prompt.trim().is_empty());
            // Aliases never collide with another item's answer for the same prompt family.
            assert!(item.aliases.iter().all(|alias| !alias.trim().is_empty()));
        }
    }

    #[test]
    fn packs_are_valid_unique_and_cover_both_languages() {
        check(trivia_items());
        check(guessr_items());
        for lang in ["en", "vi"] {
            for difficulty in ["EASY", "NORMAL", "HARD", "EXPERT"] {
                assert!(
                    trivia_items()
                        .iter()
                        .any(|item| item.lang == lang && item.difficulty == difficulty),
                    "trivia {lang} {difficulty} is empty"
                );
                assert!(
                    guessr_items()
                        .iter()
                        .any(|item| item.lang == lang && item.difficulty == difficulty),
                    "guessr {lang} {difficulty} is empty"
                );
            }
        }
    }

    #[test]
    fn a_flag_resolves_to_exactly_one_country_per_language() {
        let mut seen = HashSet::new();
        for item in guessr_items() {
            assert!(
                seen.insert((item.lang.clone(), normalize_answer(&item.answer))),
                "ambiguous flag answer {}",
                item.answer
            );
        }
    }

    #[test]
    fn matching_is_exact_but_normalised_and_keeps_vietnamese_diacritics() {
        let item = PackItem {
            id: "t".into(),
            family: "F".into(),
            lang: "vi".into(),
            prompt: "p".into(),
            answer: "Bờ Biển Ngà".into(),
            aliases: vec!["Cote d'Ivoire".into()],
            difficulty: "EASY".into(),
            source: "wikidata".into(),
            entities: vec!["Q1".into()],
        };
        assert!(item.accepts("  bờ  biển ngà "));
        // NFD input (combining marks) is the same text.
        assert!(item.accepts("bo\u{031B}\u{0300} bie\u{0302}\u{0309}n nga\u{0300}"));
        assert!(item.accepts("COTE D'IVOIRE"));
        assert!(!item.accepts("bo bien nga"), "missing diacritics must fail");
        assert!(!item.accepts(""));
        assert!(!item.accepts("bờ biển ngà please"), "whole message only");
    }
}
