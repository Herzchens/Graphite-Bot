//! How a finished reply looks in Discord (Spec §69): plain text for frequent short feedback, an
//! embed for overviews and decisions, and buttons for the next step.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serenity::all::{ButtonStyle, CreateActionRow, CreateAttachment, CreateButton, CreateEmbed};
use uuid::Uuid;

use crate::i18n::{Lang, translate};
use crate::{CommandId, CommandPayload, Reply};

const MESSAGE_LIMIT: usize = 2_000;
const EMBED_LIMIT: usize = 4_096;
const TITLE_LIMIT: usize = 256;
/// Prices and offers change; a button older than this asks for a fresh look.
const OFFER_LIFE: Duration = Duration::from_secs(15 * 60);
const OFFERS_KEPT: usize = 20_000;

/// One button: the same command with other arguments.
#[derive(Clone, Debug)]
pub(crate) struct Choice {
    pub(crate) label: &'static str,
    pub(crate) style: ButtonStyle,
    pub(crate) payload: CommandPayload,
}

pub(crate) struct Offer {
    made: Instant,
    pub(crate) user: u64,
    pub(crate) id: CommandId,
    pub(crate) payload: CommandPayload,
}

/// What the buttons on screen do. Kept in memory: after a restart the player runs the command
/// again, and every price is checked again when a button is used.
#[derive(Default)]
pub(crate) struct Offers(Mutex<HashMap<Uuid, Offer>>);

pub(crate) enum Taken {
    Yours(Offer),
    SomeoneElses,
    Gone,
}

impl Offers {
    fn put(&self, user: u64, id: CommandId, payload: CommandPayload) -> Uuid {
        let mut offers = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if offers.len() >= OFFERS_KEPT {
            offers.retain(|_, offer| offer.made.elapsed() < OFFER_LIFE);
        }
        if offers.len() >= OFFERS_KEPT {
            offers.clear();
        }
        let key = Uuid::now_v7();
        offers.insert(
            key,
            Offer {
                made: Instant::now(),
                user,
                id,
                payload,
            },
        );
        key
    }

    /// An offer can be used once, so a double click cannot buy twice.
    pub(crate) fn take(&self, key: Uuid, user: u64) -> Taken {
        let mut offers = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match offers.get(&key) {
            None => Taken::Gone,
            Some(offer) if offer.user != user => Taken::SomeoneElses,
            Some(_) => match offers.remove(&key) {
                Some(offer) if offer.made.elapsed() < OFFER_LIFE => Taken::Yours(offer),
                _ => Taken::Gone,
            },
        }
    }
}

/// Overviews and official notices; everything else is short feedback.
const fn is_overview(id: CommandId) -> bool {
    matches!(
        id,
        CommandId::Profile
            | CommandId::Stats
            | CommandId::Achievements
            | CommandId::Title
            | CommandId::Leaderboard
            | CommandId::ItemBag
            | CommandId::CatchBag
            | CommandId::Locker
            | CommandId::Equipment
            | CommandId::Aquarium
            | CommandId::Pokedex
            | CommandId::Storage
            | CommandId::Shop
            | CommandId::Npc
            | CommandId::Market
            | CommandId::Trade
            | CommandId::Clan
            | CommandId::AutoMiner
            | CommandId::AutoFisher
            | CommandId::Quests
            | CommandId::Events
            | CommandId::Case
            | CommandId::Help
    )
}

/// Cuts at a character, never inside one.
fn shorten(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut short: String = text.chars().take(limit - 1).collect();
    short.push('…');
    short
}

/// The parts of a long text, each within one message and cut at a line where possible.
pub(crate) fn messages(text: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut rest = text;
    while let Some((end, _)) = rest.char_indices().nth(MESSAGE_LIMIT) {
        let cut = rest[..end].rfind('\n').filter(|at| *at > 0).unwrap_or(end);
        parts.push(rest[..cut].to_owned());
        rest = rest[cut..].trim_start_matches('\n');
    }
    if !rest.is_empty() {
        parts.push(rest.to_owned());
    }
    parts
}

pub(crate) struct Surface {
    pub(crate) content: String,
    pub(crate) embed: Option<CreateEmbed>,
    pub(crate) rows: Vec<CreateActionRow>,
    /// The file, and the text to send where files are refused.
    pub(crate) picture: Option<(CreateAttachment, String)>,
}

fn embed(id: CommandId, text: &str) -> CreateEmbed {
    let colour = if id == CommandId::Case {
        0xC0_39_2B
    } else {
        0x5C_66_70
    };
    let card = CreateEmbed::new().colour(colour);
    let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
    let title = first.replace("**", "");
    // Discord shows mentions, times and code in a title as raw text.
    let plain = !title.trim().is_empty()
        && !title.contains(['<', '`'])
        && title.chars().count() <= TITLE_LIMIT;
    if plain && !rest.trim().is_empty() {
        card.title(title).description(shorten(rest, EMBED_LIMIT))
    } else {
        card.description(shorten(text, EMBED_LIMIT))
    }
}

/// A button anyone may use, any number of times: its custom id says what it does.
#[derive(Clone, Debug)]
pub(crate) struct Link {
    pub(crate) label: &'static str,
    pub(crate) style: ButtonStyle,
    pub(crate) custom_id: String,
}

pub(crate) fn link_row(lang: Lang, links: Vec<Link>) -> CreateActionRow {
    CreateActionRow::Buttons(
        links
            .into_iter()
            .take(5)
            .map(|link| {
                CreateButton::new(link.custom_id)
                    .label(translate(lang, link.label).into_owned())
                    .style(link.style)
            })
            .collect(),
    )
}

pub(crate) fn dress(
    offers: &Offers,
    user: u64,
    id: CommandId,
    lang: Lang,
    reply: Reply,
) -> Surface {
    let text = translate(lang, &reply.content).into_owned();
    let mut rows = Vec::new();
    let reply_is_room = !reply.links.is_empty();
    if !reply.choices.is_empty() {
        let buttons = reply
            .choices
            .into_iter()
            .take(5)
            .map(|choice| {
                let key = offers.put(user, id, choice.payload);
                CreateButton::new(format!("go:{key}"))
                    .label(translate(lang, choice.label).into_owned())
                    .style(choice.style)
            })
            .collect();
        rows.push(CreateActionRow::Buttons(buttons));
    }
    if !reply.links.is_empty() {
        rows.push(link_row(lang, reply.links));
    }
    let picture = reply.picture.map(|picture| {
        (
            CreateAttachment::bytes(picture.png, "prompt.png"),
            translate(lang, &picture.instead).into_owned(),
        )
    });
    let lines = text.lines().count();
    let as_embed = !reply_is_room && !rows.is_empty()
        || (lines > 1 && is_overview(id))
        || text.chars().count() > MESSAGE_LIMIT;
    if as_embed {
        Surface {
            content: String::new(),
            embed: Some(embed(id, &text)),
            rows,
            picture,
        }
    } else {
        Surface {
            content: text,
            embed: None,
            rows,
            picture,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_button_works_once_and_only_for_its_owner() {
        let offers = Offers::default();
        let key = offers.put(1, CommandId::Rebirth, CommandPayload::Rebirth(true));
        assert!(matches!(offers.take(key, 2), Taken::SomeoneElses));
        assert!(matches!(offers.take(key, 1), Taken::Yours(_)));
        assert!(matches!(offers.take(key, 1), Taken::Gone));
    }

    #[test]
    fn a_long_answer_is_sent_in_parts_that_discord_accepts() {
        assert_eq!(messages("short"), ["short"]);
        let line = "ệ".repeat(900);
        let text = [line.as_str(); 5].join("\n");
        let parts = messages(&text);
        assert_eq!(parts.len(), 3);
        assert_eq!(parts.join("\n"), text);
        let solid = "ệ".repeat(4_500);
        let parts = messages(&solid);
        assert!(parts.iter().all(|part| part.chars().count() <= 2_000));
        assert_eq!(parts.concat(), solid);
    }

    #[test]
    fn long_text_is_cut_between_characters() {
        assert_eq!(shorten("đường", 5), "đường");
        assert_eq!(shorten("đường dài", 6), "đường…");
    }

    #[test]
    fn short_feedback_stays_text_and_overviews_become_embeds() {
        let offers = Offers::default();
        let look = |id, text: &str| dress(&offers, 1, id, Lang::En, Reply::private(text));
        assert!(look(CommandId::Mine, "a\nb").embed.is_none());
        assert!(look(CommandId::Shop, "one line").embed.is_none());
        assert!(look(CommandId::Shop, "a\nb").embed.is_some());
        assert!(look(CommandId::Mine, &"x".repeat(2_001)).embed.is_some());
    }
}
