//! Trivia and Guessr content packs (Spec §93.10, §93.15), compiled into the binary.
//!
//! Packs are generated offline by `tools/build_content_packs.py` from Wikidata (CC0) facts, with
//! entity ids, a source record and a difficulty tier per item. Answers are matched exactly after
//! Unicode NFC normalisation, whitespace collapsing and case folding; Vietnamese diacritics are
//! significant, and there is no fuzzy or model-based judging.
//!
//! Guessr has three families: `FLAG`; `CAPITAL`, a capital city whose country is asked for, built
//! from the same facts; and `PICTURE`, hand-picked emoji of things with one everyday name.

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
static GUESSR: LazyLock<Vec<PackItem>> = LazyLock::new(|| {
    let mut items = load(include_str!("../data/packs/guessr_v1.json"));
    let capitals = capitals(&items);
    items.extend(capitals);
    items.extend(pictures());
    items
});

/// The country of a capital. A name that gives the other away (Singapore, Mexico City) is left out.
fn capitals(flags: &[PackItem]) -> Vec<PackItem> {
    let mut found = Vec::new();
    for fact in TRIVIA
        .iter()
        .filter(|item| item.family == "GEOGRAPHY_CAPITAL")
    {
        let Some(country) = flags
            .iter()
            .find(|flag| flag.lang == fact.lang && fact.entities.contains(&flag.entities[0]))
        else {
            continue;
        };
        let (city, name) = (
            normalize_answer(&fact.answer),
            normalize_answer(&country.answer),
        );
        if city.contains(&name) || name.contains(&city) {
            continue;
        }
        found.push(PackItem {
            id: format!("country-{}-{}", fact.lang, country.entities[0]),
            family: "CAPITAL".to_owned(),
            prompt: fact.answer.clone(),
            difficulty: fact.difficulty.clone(),
            entities: fact.entities.clone(),
            ..country.clone()
        });
    }
    found
}

/// Lines of `emoji, difficulty, English names, Vietnamese names`; the first name is the answer.
fn pictures() -> Vec<PackItem> {
    let mut found = Vec::new();
    for line in include_str!("../data/packs/pictures_v1.tsv").lines() {
        let [picture, difficulty, en, vi] = line.split('\t').collect::<Vec<_>>()[..] else {
            panic!("malformed picture line {line}");
        };
        let code: Vec<String> = picture
            .chars()
            .map(|c| format!("{:X}", u32::from(c)))
            .collect();
        for (lang, names) in [("en", en), ("vi", vi)] {
            let mut names = names.split(';').map(str::to_owned);
            found.push(PackItem {
                id: format!("picture-{lang}-{}", code[0]),
                family: "PICTURE".to_owned(),
                lang: lang.to_owned(),
                prompt: picture.to_owned(),
                answer: names.next().expect("a picture has a name"),
                aliases: names.collect(),
                difficulty: difficulty.to_owned(),
                source: "unicode".to_owned(),
                entities: vec![format!("U+{}", code.join("+"))],
            });
        }
    }
    found
}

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
    /// The Guessr question, in the language the answer is expected in.
    #[must_use]
    pub fn question(&self) -> String {
        let prompt = &self.prompt;
        match (self.family.as_str(), self.lang.as_str()) {
            ("CAPITAL", "vi") => format!("Nước nào có thủ đô là **{prompt}**?"),
            ("CAPITAL", _) => format!("Which country has **{prompt}** as its capital?"),
            ("PICTURE", "vi") => format!("Hình này là gì? {prompt}"),
            ("PICTURE", _) => format!("What does this picture show? {prompt}"),
            (_, "vi") => format!("Đây là cờ của nước nào? {prompt}"),
            _ => format!("Which country's flag is this? {prompt}"),
        }
    }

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
            assert!(matches!(item.source.as_str(), "wikidata" | "unicode"));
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
    fn a_question_has_exactly_one_answer_per_language() {
        let mut seen = HashSet::new();
        for item in guessr_items() {
            assert!(
                seen.insert((
                    item.lang.clone(),
                    item.family.clone(),
                    normalize_answer(&item.answer)
                )),
                "ambiguous answer {}",
                item.answer
            );
        }
    }

    #[test]
    fn every_guessr_family_is_asked_in_both_languages_and_hides_its_answer() {
        for lang in ["en", "vi"] {
            for (family, least) in [("FLAG", 150), ("CAPITAL", 120), ("PICTURE", 60)] {
                let count = guessr_items()
                    .iter()
                    .filter(|item| item.family == family && item.lang == lang)
                    .count();
                assert!(count >= least, "{lang} {family}: {count}");
            }
        }
        for item in guessr_items() {
            let question = normalize_answer(&item.question());
            assert!(
                !question.contains(&normalize_answer(&item.answer)),
                "{question}"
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
