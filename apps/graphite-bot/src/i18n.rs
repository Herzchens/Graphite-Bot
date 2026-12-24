//! Translation of finished replies (Spec §66).
//!
//! The English text is the key, as in gettext: `vi.tsv` holds one English line and its
//! Vietnamese line, with `{}` where a value goes. A reply is translated once, just before it is
//! sent, by finding the line that fits. Text without a match stays English, so a missing line is
//! never an error. Values put into a reply (names, answers) are kept as they are unless they are
//! a known sentence themselves, such as the reason after "Market:".

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use crate::names::readable;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Lang {
    #[default]
    En,
    Vi,
}

impl Lang {
    /// A stored or Discord locale; `None` for a language the bot does not speak.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text.to_ascii_lowercase().as_str() {
            "vi" => Some(Self::Vi),
            "en" | "en-us" | "en-gb" => Some(Self::En),
            _ => None,
        }
    }

    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::En => "en-US",
            Self::Vi => "vi",
        }
    }
}

const VI: &str = include_str!("vi.tsv");
/// A value is translated only if it is at least this much known text.
const SENTENCE_LETTERS: usize = 8;

enum Part {
    Text(&'static str),
    Value(usize),
}

struct Template {
    /// The English text around the values: one more piece than there are values.
    pieces: Vec<&'static str>,
    letters: usize,
    to: Vec<Part>,
}

/// Splits at `{}` and `{1}`; other braces are plain text.
fn parts(text: &'static str) -> Vec<Part> {
    let mut parts = Vec::new();
    let (mut start, mut next, mut from) = (0, 0, 0);
    while let Some(open) = text[from..].find('{').map(|at| at + from) {
        let Some(close) = text[open..].find('}').map(|at| at + open) else {
            break;
        };
        let inside = &text[open + 1..close];
        let index = if inside.is_empty() {
            next += 1;
            next - 1
        } else if let Some(index) = inside.parse::<usize>().ok().and_then(|n| n.checked_sub(1)) {
            index
        } else {
            from = open + 1;
            continue;
        };
        parts.push(Part::Text(&text[start..open]));
        parts.push(Part::Value(index));
        start = close + 1;
        from = start;
    }
    parts.push(Part::Text(&text[start..]));
    parts
}

impl Template {
    fn new(line: &'static str) -> Option<Self> {
        let (from, to) = line.split_once('\t')?;
        let pieces: Vec<&str> = from.split("{}").collect();
        let letters = pieces
            .iter()
            .flat_map(|piece| piece.chars())
            .filter(|c| c.is_alphabetic())
            .count();
        Some(Self {
            pieces,
            letters,
            to: parts(to),
        })
    }

    /// The values in `text`, if the whole of it fits.
    fn values<'t>(&self, text: &'t str) -> Option<Vec<&'t str>> {
        let (first, rest) = self.pieces.split_first()?;
        let mut left = text.strip_prefix(first)?;
        let Some((last, middle)) = rest.split_last() else {
            return left.is_empty().then(Vec::new);
        };
        left = left.strip_suffix(last)?;
        let mut values = Vec::with_capacity(rest.len());
        for piece in middle {
            let (value, after) = if piece.is_empty() {
                ("", left)
            } else {
                left.split_once(piece)?
            };
            values.push(value);
            left = after;
        }
        values.push(left);
        Some(values)
    }

    fn render(&self, values: &[&str], depth: u8) -> String {
        let mut out = String::new();
        for part in &self.to {
            match part {
                Part::Text(text) => out.push_str(text),
                Part::Value(index) => {
                    let value = values.get(*index).copied().unwrap_or_default();
                    match (depth < 3).then(|| fit(value, SENTENCE_LETTERS, depth + 1)) {
                        Some(Some(text)) => out.push_str(&text),
                        _ => out.push_str(value),
                    }
                }
            }
        }
        out
    }
}

/// Every line of the catalogue, the most specific first.
fn catalogue() -> &'static [Template] {
    static LINES: OnceLock<Vec<Template>> = OnceLock::new();
    LINES.get_or_init(|| {
        let mut lines: Vec<Template> = VI.lines().filter_map(Template::new).collect();
        lines.sort_by_key(|line| std::cmp::Reverse((line.letters, usize::MAX - line.pieces.len())));
        lines
    })
}

fn fit(text: &str, letters: usize, depth: u8) -> Option<String> {
    catalogue()
        .iter()
        .take_while(|line| line.letters >= letters)
        .find_map(|line| Some(line.render(&line.values(text)?, depth)))
}

/// Translates a line, or as many whole sentences of it as are known.
fn line(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if !trimmed.chars().any(char::is_alphabetic) {
        return None;
    }
    if let Some(done) = fit(trimmed, 2, 0) {
        return Some(text.replacen(trimmed, &done, 1));
    }
    let mut ends: Vec<usize> = text
        .match_indices(['.', '!', '?', ';'])
        .map(|(at, _)| at + 1)
        .filter(|end| text[*end..].starts_with(' '))
        .collect();
    ends.push(text.len());
    let mut out = String::new();
    let (mut start, mut found) = (0, false);
    while start < text.len() {
        let part = &text[start..];
        let gap = part.len() - part.trim_start().len();
        let begin = start + gap;
        out.push_str(&text[start..begin]);
        let known = ends
            .iter()
            .rev()
            .filter(|end| **end > begin)
            .find_map(|end| fit(&text[begin..*end], SENTENCE_LETTERS, 0).map(|done| (*end, done)));
        if let Some((end, done)) = known {
            out.push_str(&done);
            start = end;
            found = true;
        } else {
            let end = ends
                .iter()
                .copied()
                .find(|end| *end > begin)
                .unwrap_or(text.len());
            out.push_str(&text[begin..end]);
            start = end;
        }
    }
    found.then_some(out)
}

/// The text a player reads: in their language, with names in place of item keys.
pub(crate) fn translate(lang: Lang, text: &str) -> Cow<'_, str> {
    if lang == Lang::En {
        return readable(text);
    }
    let lines: Vec<Cow<'_, str>> = text
        .split('\n')
        .map(|text| line(text).map_or(Cow::Borrowed(text), Cow::Owned))
        .collect();
    Cow::Owned(readable(&lines.join("\n")).into_owned())
}

/// Languages in use, so that a post to a channel needs no database.
#[derive(Default)]
struct Known {
    /// Which server a channel belongs to.
    channels: HashMap<u64, u64>,
    guilds: HashMap<u64, Lang>,
}

fn known() -> MutexGuard<'static, Known> {
    static KNOWN: OnceLock<Mutex<Known>> = OnceLock::new();
    KNOWN
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn remember_channel(channel: u64, guild: u64) {
    known().channels.insert(channel, guild);
}

/// `None` when the server has not chosen a language.
pub(crate) fn remember_guild(guild: u64, lang: Option<Lang>) {
    let mut known = known();
    match lang {
        Some(lang) => known.guilds.insert(guild, lang),
        None => known.guilds.remove(&guild),
    };
}

pub(crate) fn guild_lang(guild: u64) -> Option<Lang> {
    known().guilds.get(&guild).copied()
}

/// The language of posts that answer nobody in particular.
pub(crate) fn channel_lang(channel: u64) -> Lang {
    let known = known();
    known
        .channels
        .get(&channel)
        .and_then(|guild| known.guilds.get(guild))
        .copied()
        .unwrap_or_default()
}

/// Adds the translated descriptions of slash commands and their options.
pub(crate) fn localize_commands(value: &mut serenity::json::Value) {
    if let Some(list) = value.as_array_mut() {
        list.iter_mut().for_each(localize_commands);
        return;
    }
    let Some(object) = value.as_object_mut() else {
        return;
    };
    // Discord allows 100 characters.
    let description = object
        .get("description")
        .and_then(|text| text.as_str())
        .and_then(line)
        .filter(|text| text.chars().count() <= 100);
    if let Some(description) = description {
        object.insert(
            "description_localizations".to_owned(),
            serenity::json::json!({ "vi": description }),
        );
    }
    if let Some(options) = object.get_mut("options") {
        localize_commands(options);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_line_is_complete_and_keeps_its_values() {
        let mut seen = std::collections::HashSet::new();
        for (number, line) in VI.lines().enumerate() {
            let number = number + 1;
            let (from, to) = line.split_once('\t').expect("a tab between the languages");
            assert!(!to.trim().is_empty() && !to.contains('\t'), "line {number}");
            assert!(seen.insert(from), "line {number} is there twice");
            let count = from.matches("{}").count();
            let mut values: Vec<usize> = parts(to)
                .into_iter()
                .filter_map(|part| match part {
                    Part::Value(index) => Some(index),
                    Part::Text(_) => None,
                })
                .collect();
            values.sort_unstable();
            assert_eq!(
                values,
                (0..count).collect::<Vec<_>>(),
                "line {number}: {to}"
            );
        }
        assert!(seen.len() > 1_000);
    }

    #[test]
    fn values_survive_and_known_reasons_inside_are_translated() {
        let template = |line| Template::new(line).unwrap();
        let paid = template("Paid {} to {}.\tĐã trả {2} số tiền {1}.");
        let values = paid.values("Paid 5 to <@7>.").unwrap();
        assert_eq!(paid.render(&values, 3), "Đã trả <@7> số tiền 5.");
        assert!(paid.values("Paid 5 to <@7>. Thanks").is_none());
        let braces = template("a {x} {}\tb {x} {}");
        assert_eq!(
            braces.render(&braces.values("a {x} 1").unwrap(), 3),
            "b {x} 1"
        );
    }

    #[test]
    fn unknown_text_and_english_stay_as_they_are() {
        assert_eq!(translate(Lang::Vi, "zzz qqq xxx"), "zzz qqq xxx");
        assert_eq!(
            translate(Lang::En, "No catches stored."),
            "No catches stored."
        );
        assert_ne!(
            translate(Lang::Vi, "No catches stored."),
            "No catches stored."
        );
    }

    #[test]
    fn sentences_are_translated_one_by_one_when_a_line_has_unknown_text() {
        let mixed = translate(Lang::Vi, "zzz qqq. No catches stored.").into_owned();
        assert!(
            mixed.starts_with("zzz qqq. ") && !mixed.contains("catches"),
            "{mixed}"
        );
    }
}
