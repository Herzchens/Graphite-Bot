#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandId {
    Help,
    Register,
    Tos,
    Profile,
    Balance,
    Bank,
    Transactions,
    ItemBag,
    CatchBag,
    Aquarium,
    Pokedex,
    Locker,
    Equipment,
    Equip,
    Unequip,
    Item,
    Unbind,
    Fish,
    Bait,
    ChatXp,
    Storage,
    Discard,
    Trash,
    Open,
    Lottery,
    Settings,
    Mine,
    Pay,
    Sell,
    Buy,
    Quests,
    Leaderboard,
    Market,
    Trade,
    AutoMiner,
    AutoFisher,
    Clan,
    Minigame,
    Forge,
    Repair,
    Enchant,
    Combine,
    Master,
    Reroll,
    Slot,
    Smelt,
    Upgrade,
    Bind,
    Rebirth,
    Stats,
    Activity,
    Level,
    Achievements,
    Title,
    Notifications,
    Shop,
    Npc,
    Events,
    Case,
    Appeal,
    Config,
}

impl CommandId {
    /// The command of a canonical name or stable alias, in any case.
    #[must_use]
    pub fn from_token(token: &str) -> Option<Self> {
        Some(match token.to_ascii_lowercase().as_str() {
            "help" | "h" => Self::Help,
            "register" | "reg" => Self::Register,
            "tos" => Self::Tos,
            "profile" | "p" => Self::Profile,
            "stats" | "st" => Self::Stats,
            "balance" | "bal" | "wallet" => Self::Balance,
            "bank" | "bk" => Self::Bank,
            "transactions" | "tx" => Self::Transactions,
            "settings" | "set" => Self::Settings,
            "notifications" | "nt" => Self::Notifications,
            "activity" | "act" => Self::Activity,
            "level" | "lvl" => Self::Level,
            "rebirth" | "rb" => Self::Rebirth,
            "itembag" | "ib" | "bag" => Self::ItemBag,
            "catchbag" | "cb" | "fb" => Self::CatchBag,
            "aquarium" | "aq" => Self::Aquarium,
            "pokedex" | "dex" => Self::Pokedex,
            "locker" | "lk" | "tools" => Self::Locker,
            "equipment" | "eq" | "gear" => Self::Equipment,
            "equip" => Self::Equip,
            "unequip" => Self::Unequip,
            "item" => Self::Item,
            "discard" | "disc" => Self::Discard,
            "trash" => Self::Trash,
            "storage" => Self::Storage,
            "open" => Self::Open,
            "mine" | "m" => Self::Mine,
            "fish" | "f" => Self::Fish,
            "bait" => Self::Bait,
            "quest" | "quests" | "q" => Self::Quests,
            "achievements" | "ach" => Self::Achievements,
            "title" | "titles" => Self::Title,
            "leaderboard" | "lb" | "top" => Self::Leaderboard,
            "npc" => Self::Npc,
            "shop" | "sh" => Self::Shop,
            "buy" => Self::Buy,
            "sell" => Self::Sell,
            "repair" | "rep" => Self::Repair,
            "forge" | "fg" => Self::Forge,
            "smelt" | "sm" => Self::Smelt,
            "upgrade" | "up" => Self::Upgrade,
            "enchant" | "ench" => Self::Enchant,
            "combine" => Self::Combine,
            "slot" => Self::Slot,
            "master" => Self::Master,
            "reroll" | "rr" => Self::Reroll,
            "soulbind" | "sb" | "bind" => Self::Bind,
            "unbind" | "ub" => Self::Unbind,
            "pay" | "send" => Self::Pay,
            "market" | "mk" => Self::Market,
            "trade" | "tr" => Self::Trade,
            "lottery" | "lot" => Self::Lottery,
            "clan" | "cl" => Self::Clan,
            "autominer" | "am" => Self::AutoMiner,
            "autofisher" | "af" => Self::AutoFisher,
            "events" | "ev" => Self::Events,
            "minigame" | "mg" => Self::Minigame,
            "case" => Self::Case,
            "appeal" => Self::Appeal,
            "config" | "cfg" => Self::Config,
            "chatxp" => Self::ChatXp,
            _ => return None,
        })
    }
}

/// A Minigame with a command of its own.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GameCommand {
    Trivia,
    WordChain,
    Wordle,
    Hangman,
    Typing,
    Guessr,
    MathRush,
    BombParty,
    TwoTruths,
    Werewolf,
}

impl GameCommand {
    /// The game of a canonical name or stable alias, in any case.
    #[must_use]
    pub fn from_token(token: &str) -> Option<Self> {
        Some(match token.to_ascii_lowercase().as_str() {
            "trivia" | "trv" => Self::Trivia,
            "wordchain" | "wc" => Self::WordChain,
            "wordle" | "wd" => Self::Wordle,
            "hangman" | "hm" => Self::Hangman,
            "typing" | "type" => Self::Typing,
            "guessr" | "gr" => Self::Guessr,
            "mathrush" | "mr" => Self::MathRush,
            "bombparty" | "bp" => Self::BombParty,
            "twotruths" | "ttl" => Self::TwoTruths,
            "werewolf" | "ww" => Self::Werewolf,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParsedTextCommand<'a> {
    pub id: CommandId,
    /// Set when a game was called by its own name; `id` is then [`CommandId::Minigame`].
    pub game: Option<GameCommand>,
    pub args: &'a str,
}

#[must_use]
pub fn parse_text_command<'a>(
    input: &'a str,
    bot_user_id: u64,
    guild_prefix: Option<&str>,
) -> Option<ParsedTextCommand<'a>> {
    let input = input.trim_start();

    if let Some(rest) = strip_mention_prefix(input, bot_user_id) {
        return parse_tail(rest);
    }

    let mut best: Option<(usize, &'a str)> = None;
    for prefix in [Some("graphite"), guild_prefix, Some("g")]
        .into_iter()
        .flatten()
    {
        // `None` also when the length falls inside a character, as it often does in Vietnamese chat.
        let Some((head, rest)) = input.split_at_checked(prefix.len()) else {
            continue;
        };
        if prefix.is_empty() {
            continue;
        }
        if head.eq_ignore_ascii_case(prefix) && best.is_none_or(|(length, _)| prefix.len() > length)
        {
            best = Some((prefix.len(), rest));
        }
    }

    best.and_then(|(_, rest)| parse_tail(rest))
}

fn parse_tail(rest: &str) -> Option<ParsedTextCommand<'_>> {
    let rest = rest.trim_start();
    if rest.is_empty() {
        return None;
    }

    let token_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let token = &rest[..token_end];
    let args = rest[token_end..].trim_start();
    let game = GameCommand::from_token(token);
    let id = match game {
        Some(_) => CommandId::Minigame,
        None => CommandId::from_token(token)?,
    };
    Some(ParsedTextCommand { id, game, args })
}

fn strip_mention_prefix(input: &str, bot_user_id: u64) -> Option<&str> {
    let inner = input.strip_prefix("<@")?;
    let inner = inner.strip_prefix('!').unwrap_or(inner);
    let close = inner.find('>')?;
    let user_id = inner[..close].parse::<u64>().ok()?;
    if user_id != bot_user_id {
        return None;
    }
    Some(&inner[(close + 1)..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_prefix_supports_joined_and_spaced_forms() {
        let cases = [
            ("gbalance", CommandId::Balance),
            ("g balance", CommandId::Balance),
            ("graphitebalance", CommandId::Balance),
            ("graphite balance", CommandId::Balance),
            ("G BAL", CommandId::Balance),
            ("g wallet", CommandId::Balance),
            ("gbank", CommandId::Bank),
            ("g bk", CommandId::Bank),
            ("gib", CommandId::ItemBag),
            ("g bag", CommandId::ItemBag),
            ("gcb", CommandId::CatchBag),
            ("g tools", CommandId::Locker),
            ("ggear", CommandId::Equipment),
            ("gunbind", CommandId::Unbind),
            ("g ub", CommandId::Unbind),
            ("gfish", CommandId::Fish),
            ("g f", CommandId::Fish),
            ("gmine", CommandId::Mine),
            ("g m", CommandId::Mine),
            ("gpay", CommandId::Pay),
        ];

        for (input, expected) in cases {
            assert_eq!(parse_text_command(input, 42, None).unwrap().id, expected);
        }
    }

    #[test]
    fn ordinary_chat_in_any_alphabet_is_not_a_command() {
        for text in [
            "đi chơi không",
            "chào bạn nhé",
            "ừ",
            "👋 hello there",
            "graphit\u{e9}",
        ] {
            assert!(parse_text_command(text, 42, Some("đđ")).is_none(), "{text}");
        }
    }

    #[test]
    fn a_game_can_be_called_by_its_own_name() {
        let parsed = parse_text_command("g wd crane", 42, None).unwrap();
        assert_eq!(parsed.id, CommandId::Minigame);
        assert_eq!(parsed.game, Some(GameCommand::Wordle));
        assert_eq!(parsed.args, "crane");
    }

    #[test]
    fn a_server_prefix_works_beside_the_global_ones() {
        for text in ["!mine", "! m", "g mine", "đ!mine"] {
            let prefix = if text.starts_with('đ') { "đ!" } else { "!" };
            let parsed = parse_text_command(text, 42, Some(prefix)).unwrap();
            assert_eq!(parsed.id, CommandId::Mine, "{text}");
        }
        assert!(parse_text_command("!mine", 42, None).is_none());
    }

    #[test]
    fn longest_matching_prefix_wins() {
        let parsed = parse_text_command("graphite tx", 42, Some("graph")).unwrap();
        assert_eq!(parsed.id, CommandId::Transactions);
    }

    #[test]
    fn mention_prefix_accepts_both_discord_forms() {
        assert_eq!(
            parse_text_command("<@42> p", 42, None).unwrap().id,
            CommandId::Profile
        );
        assert_eq!(
            parse_text_command("<@!42>p", 42, None).unwrap().id,
            CommandId::Profile
        );
        assert!(parse_text_command("<@41> p", 42, None).is_none());
    }

    #[test]
    fn arguments_are_not_reparsed_as_command_tokens() {
        let parsed = parse_text_command("g register accept 3", 42, None).unwrap();
        assert_eq!(parsed.id, CommandId::Register);
        assert_eq!(parsed.args, "accept 3");

        let bank = parse_text_command("g bank withdraw 500", 42, None).unwrap();
        assert_eq!(bank.id, CommandId::Bank);
        assert_eq!(bank.args, "withdraw 500");

        let equip =
            parse_text_command("g equip 018f0f86-1234-7abc-8def-1234567890ab", 42, None).unwrap();
        assert_eq!(equip.id, CommandId::Equip);
        assert_eq!(equip.args, "018f0f86-1234-7abc-8def-1234567890ab");

        let unbind =
            parse_text_command("g unbind 018f0f86-1234-7abc-8def-1234567890ab", 42, None).unwrap();
        assert_eq!(unbind.id, CommandId::Unbind);
        assert_eq!(unbind.args, "018f0f86-1234-7abc-8def-1234567890ab");
    }
}
