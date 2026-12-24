//! What a player sees about themselves, other players and their server: profile and its privacy,
//! single statistics, notifications, active events, cases and server settings.

use graphite_core::GameCommand;
use graphite_services::{
    GuildSettings, GuildSettingsChange, GuildSettingsError, Notification, NotificationError,
    NotificationMode, PROFILE_FIELDS, PlayerSettingsError, PrivacyChange,
};
use tracing::error;

use crate::{
    App, CommandPayload, NO_ACCOUNT, Reply, internal_error, parse_user_id, render_achievements,
    render_case, render_stats,
};

const NOTIFICATIONS_USAGE: &str = "Usage: `/notifications` or `/notifications category:<name> delivery:<off|inbox|dm|channel|both>`.";
pub(crate) const CONFIG_USAGE: &str = "Usage: `/config`, `/config prefix:<text or none>`, `/config level_messages:<on|off>` or `/config games:<allow here|remove here|everywhere>`.";

fn words(payload: &CommandPayload) -> Vec<&str> {
    match payload {
        CommandPayload::Words(args) => args.split_whitespace().collect(),
        _ => Vec::new(),
    }
}

impl App {
    /// `/profile [user]`: every section its owner shows, the same for the owner as for anyone else.
    pub(crate) async fn profile_reply(&self, viewer: u64, payload: CommandPayload) -> Reply {
        let target = match words(&payload).as_slice() {
            [] => viewer,
            [user] => match parse_user_id(user) {
                Some(user) => user,
                None => return Reply::private("Usage: `/profile` or `/profile user:@someone`."),
            },
            _ => return Reply::private("Usage: `/profile` or `/profile user:@someone`."),
        };
        if let Err(reply) = self.refresh_bank_interest(target).await {
            return reply;
        }
        let pool = self.store.pool();
        let fields = match graphite_services::public_profile_fields_v1(pool, target).await {
            Ok(Some(fields)) => fields,
            Ok(None) if target == viewer => return Reply::private(NO_ACCOUNT),
            Ok(None) => return Reply::private("That person has no Graphite account."),
            Err(error) => return internal_error("load that profile", error),
        };
        let shows = |field: &str| fields.iter().any(|shown| shown == field);
        let stats = match graphite_services::load_player_stats(pool, target).await {
            Ok(stats) => stats,
            Err(error) => return internal_error("load that profile", error),
        };
        let mut lines = vec![format!("**<@{target}>'s Graphite profile**")];
        if shows("LEVEL") {
            lines.push(format!(
                "Rebirth {} | Level {}",
                stats.rebirth_count, stats.account_level
            ));
        }
        if shows("CLAN") {
            match graphite_services::load_clan(pool, target).await {
                Ok(Some(clan)) => {
                    lines.push(format!(
                        "Clan: [{}] {} (level {})",
                        clan.tag, clan.name, clan.level
                    ));
                }
                Ok(None) => {}
                Err(error) => return internal_error("load that profile", error),
            }
        }
        if shows("NET_WORTH") {
            match graphite_services::estimated_net_worth_v1(pool, target).await {
                // Someone who owns only Money would otherwise show their exact balance.
                Ok(worth) if shows("BALANCE") => {
                    lines.push(format!("Estimated Net Worth: {} Money", worth.total()));
                }
                Ok(worth) => lines.push(format!(
                    "Estimated Net Worth: about {} Money",
                    two_digits(worth.total())
                )),
                // One unreadable item must not take the whole profile away.
                Err(error) => error!(%error, "failed to estimate a net worth"),
            }
        }
        if shows("BALANCE") {
            match self.store.profile_for_discord(target).await {
                Ok(Some(profile)) => lines.push(format!(
                    "Wallet: {} | Bank: {}",
                    profile.wallet.get(),
                    profile.bank.get()
                )),
                Ok(None) => {}
                Err(error) => return internal_error("load that profile", error),
            }
        }
        if shows("ACTIVITY") {
            lines.push(format!(
                "Activity EXP: {} (level {})",
                stats.activity_xp_points, stats.activity_level
            ));
        }
        if shows("STATS") {
            lines.push(format!(
                "Expeditions: {} | Blocks: {} | Monsters: {} | Casts: {} | Quests claimed: {}",
                stats.successful_expeditions,
                stats.blocks_mined,
                stats.monsters_killed,
                stats.fishing_casts,
                stats.quests_claimed
            ));
        }
        if shows("EQUIPMENT") {
            match self.items.equipment(target).await {
                Ok(items) => {
                    let gear: Vec<&str> = items
                        .iter()
                        .map(|entry| {
                            entry
                                .item
                                .definition_key
                                .strip_prefix("equipment.")
                                .unwrap_or(&entry.item.definition_key)
                        })
                        .collect();
                    if !gear.is_empty() {
                        lines.push(format!("Gear: {}", gear.join(", ")));
                    }
                }
                Err(error) => return internal_error("load that profile", error),
            }
        }
        if shows("ACHIEVEMENTS") {
            // Three at most; the newest tiers are not recorded, so the first three stand for all.
            let earned = stats.achievements();
            if !earned.is_empty() {
                let shown = earned.len().min(3);
                lines.push(format!("Achievements: {}", earned[..shown].join(", ")));
            }
        }
        if lines.len() == 1 {
            lines.push("This profile is private.".to_owned());
        }
        Reply::public(lines.join("\n"))
    }

    pub(crate) async fn stats_reply(&self, user: u64) -> Reply {
        match graphite_services::load_player_stats(self.store.pool(), user).await {
            Ok(stats) => Reply::private(render_stats(&stats)),
            Err(error) => internal_error("load your statistics", error),
        }
    }

    pub(crate) async fn level_reply(&self, user: u64) -> Reply {
        match graphite_services::load_player_stats(self.store.pool(), user).await {
            Ok(stats) => Reply::private(match stats.xp_to_next {
                Some(next) => format!(
                    "Rebirth {} | Level {} | {}/{next} XP to the next level.",
                    stats.rebirth_count, stats.account_level, stats.xp_into_level
                ),
                None => format!(
                    "Rebirth {} | Level {}: the maximum. `/rebirth` starts again with a permanent bonus.",
                    stats.rebirth_count, stats.account_level
                ),
            }),
            Err(error) => internal_error("load your level", error),
        }
    }

    pub(crate) async fn activity_reply(&self, user: u64) -> Reply {
        match graphite_services::load_player_stats(self.store.pool(), user).await {
            Ok(stats) => Reply::private(format!(
                "Activity EXP: {} (level {}). Spend it on repairs, upgrades and enchanting.",
                stats.activity_xp_points, stats.activity_level
            )),
            Err(error) => internal_error("load your Activity EXP", error),
        }
    }

    pub(crate) async fn achievements_reply(&self, user: u64) -> Reply {
        match graphite_services::load_player_stats(self.store.pool(), user).await {
            Ok(stats) => {
                let text = render_achievements(&stats);
                Reply::private(if text.is_empty() {
                    "No achievements yet. Mine, fish, fight and claim quests to earn some."
                        .to_owned()
                } else {
                    text.trim().to_owned()
                })
            }
            Err(error) => internal_error("load your achievements", error),
        }
    }

    pub(crate) async fn events_reply(&self, guild: Option<u64>) -> Reply {
        match graphite_services::events_open_v1(self.store.pool()).await {
            Ok(events) => {
                let lines: Vec<String> = events
                    .iter()
                    .filter(|event| {
                        event.state == "ACTIVE"
                            && (event.guild_id.is_none() || event.guild_id == guild)
                    })
                    .map(|event| {
                        let effect = match event.family.as_str() {
                            "ACTIVITY_EXP" => "Activity EXP",
                            "ACTION_SPEED" => "action speed",
                            other => other,
                        };
                        format!(
                            "**{}**: +{}% {effect}{}",
                            event.name,
                            event.value_bp / 100,
                            event.seconds_left.map_or_else(String::new, |left| format!(
                                ", {} min left",
                                (left + 59) / 60
                            ))
                        )
                    })
                    .collect();
                Reply::private(if lines.is_empty() {
                    "No event is running.".to_owned()
                } else {
                    lines.join("\n")
                })
            }
            Err(error) => internal_error("read the events", error),
        }
    }

    /// `/case`: the caller's own cases. Details follow the verdict only after GUILTY.
    pub(crate) async fn case_reply(&self, user: u64) -> Reply {
        match graphite_services::enforcement_cases_v1(self.store.pool(), user).await {
            Ok(cases) if cases.is_empty() => Reply::private("You have no cases."),
            Ok(cases) => Reply::private(
                cases
                    .iter()
                    .take(5)
                    .map(|case| {
                        format!(
                            "Case #{}{}\n{}",
                            case.case_no,
                            if case.released { " (closed)" } else { "" },
                            // A sanction notice repeats the number, which is already in the heading.
                            render_case(case, false)
                                .replace(&format!("Case #{}\n", case.case_no), "")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            ),
            Err(error) => internal_error("read your cases", error),
        }
    }

    pub(crate) async fn notifications_reply(
        &self,
        user: u64,
        channel: u64,
        payload: CommandPayload,
    ) -> Reply {
        let pool = self.store.pool();
        match words(&payload).as_slice() {
            [] => match graphite_services::read_notifications_v1(pool, user).await {
                Ok((rows, _)) if rows.is_empty() => {
                    Reply::private("No notifications yet.".to_owned())
                }
                Ok((rows, older)) => {
                    let mut lines: Vec<String> = rows
                        .iter()
                        .map(|row| {
                            format!(
                                "{}<t:{}:R> {}",
                                if row.unread { "**New** " } else { "" },
                                row.created_at,
                                render_notification(row)
                            )
                        })
                        .collect();
                    if older > 0 {
                        lines.push(format!("{older} older unread; run this again to see them."));
                    }
                    Reply::private(lines.join("\n"))
                }
                Err(error) => internal_error("read your notifications", error),
            },
            [category, mode] => {
                let Some(mode) = NotificationMode::parse(mode) else {
                    return Reply::private(NOTIFICATIONS_USAGE);
                };
                match graphite_services::set_notification_mode_v1(
                    pool, user, category, mode, channel,
                )
                .await
                {
                    Ok(()) => Reply::private("Saved."),
                    Err(NotificationError::Database(error)) => {
                        internal_error("change your notifications", error)
                    }
                    Err(error) => Reply::private(format!("Notifications: {error}.")),
                }
            }
            _ => Reply::private(NOTIFICATIONS_USAGE),
        }
    }

    /// `/settings privacy:<preset>`, `show:<section>` or `hide:<section>`.
    pub(crate) async fn privacy_reply(&self, user: u64, setting: &str, value: &str) -> Reply {
        let change = match (setting, value.to_ascii_lowercase().as_str()) {
            ("privacy", "public") => PrivacyChange::Public,
            ("privacy", "limited") => PrivacyChange::Limited,
            ("privacy", "private") => PrivacyChange::Private,
            ("show" | "hide", field) => PrivacyChange::Field {
                field: field.to_owned(),
                shown: setting == "show",
            },
            _ => {
                return Reply::private("Privacy is `public`, `limited` or `private`.");
            }
        };
        match graphite_services::change_privacy_v1(self.store.pool(), user, &change).await {
            Ok(fields) if fields.is_empty() => Reply::private("Your profile shows nothing."),
            Ok(fields) => Reply::private(format!(
                "Your profile shows: {}.",
                fields.join(", ").to_ascii_lowercase()
            )),
            Err(PlayerSettingsError::Database(error)) => {
                internal_error("change your privacy", error)
            }
            Err(PlayerSettingsError::UnknownField) => Reply::private(format!(
                "Profile sections: {}.",
                PROFILE_FIELDS.join(", ").to_ascii_lowercase()
            )),
            Err(error) => Reply::private(format!("Settings: {error}.")),
        }
    }

    /// `/config` after the Manage Guild check. Returns the new settings with the reply.
    pub(crate) async fn config_reply(
        &self,
        guild: u64,
        channel: u64,
        user: u64,
        options: &str,
    ) -> (Reply, Option<GuildSettings>) {
        let pool = self.store.pool();
        let change = match options.split_whitespace().collect::<Vec<_>>().as_slice() {
            [] => None,
            ["prefix", "none"] => Some(GuildSettingsChange::Prefix(None)),
            ["prefix", prefix] => Some(GuildSettingsChange::Prefix(Some((*prefix).to_owned()))),
            ["level_messages", state @ ("on" | "off")] => {
                Some(GuildSettingsChange::LevelMessages(*state == "on"))
            }
            ["games", "everywhere"] => Some(GuildSettingsChange::GamesEverywhere),
            ["games", state @ ("allow" | "remove")] => Some(GuildSettingsChange::GameChannel {
                channel,
                allowed: *state == "allow",
            }),
            _ => return (Reply::private(CONFIG_USAGE), None),
        };
        let result = match &change {
            Some(change) => {
                graphite_services::change_guild_settings_v1(pool, guild, user, change).await
            }
            None => graphite_services::guild_settings_v1(pool, guild).await,
        };
        match result {
            Ok(settings) => {
                let games = if settings.game_channels.is_empty() {
                    "every channel".to_owned()
                } else {
                    settings
                        .game_channels
                        .iter()
                        .map(|channel| format!("<#{channel}>"))
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                let text = format!(
                    "Prefix: {}\nLevel-up messages: {}\nMinigames: {games}\n{CONFIG_USAGE}",
                    settings
                        .prefix
                        .as_ref()
                        .map_or_else(|| "g, graphite".to_owned(), |p| format!("g, graphite, {p}")),
                    if settings.level_messages { "on" } else { "off" },
                );
                (Reply::private(text), Some(settings))
            }
            Err(GuildSettingsError::Database(error)) => {
                (internal_error("read the server settings", error), None)
            }
            Err(error) => (Reply::private(format!("Settings: {error}.")), None),
        }
    }
}

pub(crate) const NPC_TEXT: &str = "**NPC services**\n`/shop` and `/buy`: goods and Enchant Books\n`/sell`: materials, or `catch` for your fish\n`/forge`, `/smelt`, `/repair`: gear and materials\n`/upgrade`, `/enchant`, `/combine`, `/slot`, `/soulbind`: improve gear\n`/storage`: more room\n`/lottery`: the lottery";

/// Rounded down to two significant digits.
fn two_digits(value: i64) -> i64 {
    let mut unit = 1;
    while (value / unit).abs() >= 100 {
        unit *= 10;
    }
    value / unit * unit
}

/// The text of a notification, written when it is read or sent.
pub(crate) fn render_notification(row: &Notification) -> String {
    let text = |key: &str| row.params.get(key).and_then(|value| value.as_str());
    let number = |key: &str| row.params.get(key).and_then(|value| value.as_i64());
    let user = || text("user").map_or_else(|| "someone".to_owned(), |id| format!("<@{id}>"));
    // `resource.ingot.iron` is stored; the last part reads well enough in one line.
    let item = || {
        text("item")
            .and_then(|key| key.rsplit('.').next())
            .unwrap_or("item")
            .replace('_', " ")
    };
    match row.kind.as_str() {
        "ITEMS_SOLD" if row.events > 1 => format!(
            "{} Market sales worth {} Money before fees.",
            row.events, row.amount
        ),
        "ITEMS_SOLD" => format!(
            "Your {} sold on the Market for {} Money before fees.",
            item(),
            row.amount
        ),
        "LISTING_RETURNED" => format!(
            "Market listing #{} ({}) expired and came back to you.",
            number("listing").unwrap_or_default(),
            item()
        ),
        "TRADE_OPENED" => format!("{} opened a trade with you. See `/trade`.", user()),
        "MONEY_RECEIVED" => format!("{} sent you {} Money.", user(), row.amount),
        "LOTTERY_WON" => format!(
            "You won Lottery round #{}!",
            number("round").unwrap_or_default()
        ),
        "CLAN_WEEK_REWARD" => format!(
            "Weekly Clan reward: {} Money and {} Activity EXP.",
            row.amount,
            number("activity_xp").unwrap_or_default()
        ),
        "JOB_READY_REPAIR" => "A repair is finished. Collect it with `/repair`.".to_owned(),
        "JOB_READY_SMELT" => "Smelting is finished. Collect it with `/smelt`.".to_owned(),
        kind if kind.starts_with("JOB_READY_") => {
            "The Forge is finished. Collect it with `/forge`.".to_owned()
        }
        "TRIP_READY_MINER" => "Your Auto Miner is back. Collect with `/autominer`.".to_owned(),
        "TRIP_READY_FISHER" => "Your Auto Fisher is back. Collect with `/autofisher`.".to_owned(),
        "CASE_RESTRICTION" => format!(
            "Case #{} now limits what your account can do. See `/case`.",
            number("case").unwrap_or_default()
        ),
        "CASE_VERDICT" => format!(
            "Case #{} was decided: {}. See `/case`.",
            number("case").unwrap_or_default(),
            text("verdict")
                .unwrap_or_default()
                .replace('_', " ")
                .to_lowercase()
        ),
        "CASE_RELEASED" => format!(
            "Case #{} no longer limits your account.",
            number("case").unwrap_or_default()
        ),
        "APPEAL_DECIDED" => format!(
            "Your appeal for case #{} was {}.",
            number("case").unwrap_or_default(),
            text("state").unwrap_or_default().to_lowercase()
        ),
        _ => "You have news in Graphite.".to_owned(),
    }
}

/// The `/minigame` input that means the same as a game's own command.
pub(crate) fn game_input(game: GameCommand, args: &str) -> String {
    let args = args.trim();
    let (first, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
    let first = first.to_ascii_lowercase();
    let options = |known: &[&str]| {
        args.split_whitespace().all(|word| {
            known.iter().any(|option| option.eq_ignore_ascii_case(word))
                || word.parse::<u8>().is_ok()
        })
    };
    let text = match (game, first.as_str()) {
        (GameCommand::Trivia, "room") => format!("troom {rest}"),
        (GameCommand::Trivia, "ambient") => format!("ambient {rest}"),
        (GameCommand::Trivia, _) if options(&["en", "vi", "easy", "normal", "hard", "expert"]) => {
            format!("trivia {args}")
        }
        (GameCommand::Trivia, _) => format!("answer {args}"),
        (GameCommand::WordChain, _) => format!("wordchain {args}"),
        (GameCommand::Wordle, "") => "wordle".to_owned(),
        (GameCommand::Wordle, "room") => format!("wroom {rest}"),
        (GameCommand::Wordle, _) => args.to_owned(),
        (GameCommand::Hangman, "" | "easy" | "hard") => format!("hangman {args}"),
        (GameCommand::Hangman, "room") => format!("hroom {rest}"),
        (GameCommand::Hangman, "daily") => format!("daily hangman {rest}"),
        (GameCommand::Hangman, _) => args.to_owned(),
        (GameCommand::Typing, "room") => format!("race {rest}"),
        (GameCommand::Typing, "relay") => format!("relay {rest}"),
        (GameCommand::Typing, _) if options(&["en", "vi", "sprint", "standard", "endurance"]) => {
            format!("typing {args}")
        }
        (GameCommand::Typing, _) => format!("type {args}"),
        (GameCommand::Guessr, "room") => format!("groom {rest}"),
        (GameCommand::Guessr, "daily") if matches!(rest.trim(), "" | "en" | "vi") => {
            format!("daily guessr {rest}")
        }
        (GameCommand::Guessr, "daily") => format!("daily guess {rest}"),
        (GameCommand::Guessr, "streak") if matches!(rest.trim(), "" | "en" | "vi") => {
            format!("streak {rest}")
        }
        (GameCommand::Guessr, "streak") => format!("sguess {rest}"),
        (GameCommand::Guessr, _)
            if options(&["en", "vi", "easy", "normal", "hard", "expert", "reveal"]) =>
        {
            format!("guessr {args}")
        }
        (GameCommand::Guessr, _) => format!("guess {args}"),
        (GameCommand::MathRush, "") => "math".to_owned(),
        (GameCommand::MathRush, "room") => format!("mrush {rest}"),
        (GameCommand::MathRush, _) => args.to_owned(),
        (GameCommand::BombParty, _) => format!("bomb {args}"),
        (GameCommand::TwoTruths, _) => format!("truths {args}"),
        (GameCommand::Werewolf, _) => format!("werewolf {args}"),
    };
    text.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::{game_input, two_digits};
    use graphite_core::GameCommand as G;

    #[test]
    fn a_public_net_worth_is_rounded() {
        for (exact, shown) in [
            (0, 0),
            (99, 99),
            (105, 100),
            (918_273, 910_000),
            (-1234, -1200),
        ] {
            assert_eq!(two_digits(exact), shown);
        }
        assert_eq!(two_digits(i64::MAX), 9_200_000_000_000_000_000);
    }

    #[test]
    fn a_game_command_becomes_the_same_minigame_input() {
        for (game, args, expected) in [
            (G::Wordle, "", "wordle"),
            (G::Wordle, "crane", "crane"),
            (G::Wordle, "daily", "daily"),
            (G::Wordle, "room create race", "wroom create race"),
            (G::Hangman, "", "hangman"),
            (G::Hangman, "Hard", "hangman Hard"),
            (G::Hangman, "e", "e"),
            (G::Hangman, "daily e", "daily hangman e"),
            (G::Typing, "vi sprint", "typing vi sprint"),
            (G::Typing, "Hello there, you", "type Hello there, you"),
            (G::Guessr, "daily", "daily guessr"),
            (G::Guessr, "daily Viet Nam", "daily guess Viet Nam"),
            (G::Guessr, "Viet Nam", "guess Viet Nam"),
            (G::Guessr, "vi hard", "guessr vi hard"),
            (G::Trivia, "en 5", "trivia en 5"),
            (G::Trivia, "Paris", "answer Paris"),
            (G::MathRush, "", "math"),
            (G::MathRush, "42", "42"),
            (G::BombParty, "create", "bomb create"),
            (G::Werewolf, "join", "werewolf join"),
        ] {
            assert_eq!(game_input(game, args), expected, "{game:?} {args}");
        }
    }
}
