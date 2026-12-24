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
}

impl CommandId {
    #[must_use]
    pub fn from_token(token: &str) -> Option<Self> {
        if token.eq_ignore_ascii_case("bind") {
            Some(Self::Bind)
        } else if token.eq_ignore_ascii_case("rebirth") {
            Some(Self::Rebirth)
        } else if token.eq_ignore_ascii_case("upgrade") || token.eq_ignore_ascii_case("up") {
            Some(Self::Upgrade)
        } else if token.eq_ignore_ascii_case("smelt") {
            Some(Self::Smelt)
        } else if token.eq_ignore_ascii_case("slot") {
            Some(Self::Slot)
        } else if token.eq_ignore_ascii_case("master") {
            Some(Self::Master)
        } else if token.eq_ignore_ascii_case("reroll") || token.eq_ignore_ascii_case("rr") {
            Some(Self::Reroll)
        } else if token.eq_ignore_ascii_case("combine") {
            Some(Self::Combine)
        } else if token.eq_ignore_ascii_case("enchant") {
            Some(Self::Enchant)
        } else if token.eq_ignore_ascii_case("repair") {
            Some(Self::Repair)
        } else if token.eq_ignore_ascii_case("forge") {
            Some(Self::Forge)
        } else if token.eq_ignore_ascii_case("help") || token.eq_ignore_ascii_case("h") {
            Some(Self::Help)
        } else if token.eq_ignore_ascii_case("register") || token.eq_ignore_ascii_case("reg") {
            Some(Self::Register)
        } else if token.eq_ignore_ascii_case("tos") {
            Some(Self::Tos)
        } else if token.eq_ignore_ascii_case("profile") || token.eq_ignore_ascii_case("p") {
            Some(Self::Profile)
        } else if token.eq_ignore_ascii_case("balance")
            || token.eq_ignore_ascii_case("bal")
            || token.eq_ignore_ascii_case("wallet")
        {
            Some(Self::Balance)
        } else if token.eq_ignore_ascii_case("bank") || token.eq_ignore_ascii_case("bk") {
            Some(Self::Bank)
        } else if token.eq_ignore_ascii_case("transactions") || token.eq_ignore_ascii_case("tx") {
            Some(Self::Transactions)
        } else if token.eq_ignore_ascii_case("itembag")
            || token.eq_ignore_ascii_case("ib")
            || token.eq_ignore_ascii_case("bag")
        {
            Some(Self::ItemBag)
        } else if token.eq_ignore_ascii_case("catchbag")
            || token.eq_ignore_ascii_case("cb")
            || token.eq_ignore_ascii_case("fb")
        {
            Some(Self::CatchBag)
        } else if token.eq_ignore_ascii_case("locker")
            || token.eq_ignore_ascii_case("lk")
            || token.eq_ignore_ascii_case("tools")
        {
            Some(Self::Locker)
        } else if token.eq_ignore_ascii_case("equipment")
            || token.eq_ignore_ascii_case("eq")
            || token.eq_ignore_ascii_case("gear")
        {
            Some(Self::Equipment)
        } else if token.eq_ignore_ascii_case("equip") {
            Some(Self::Equip)
        } else if token.eq_ignore_ascii_case("unequip") {
            Some(Self::Unequip)
        } else if token.eq_ignore_ascii_case("item") {
            Some(Self::Item)
        } else if token.eq_ignore_ascii_case("unbind") || token.eq_ignore_ascii_case("ub") {
            Some(Self::Unbind)
        } else if token.eq_ignore_ascii_case("fish") || token.eq_ignore_ascii_case("f") {
            Some(Self::Fish)
        } else if token.eq_ignore_ascii_case("chatxp") {
            Some(Self::ChatXp)
        } else if token.eq_ignore_ascii_case("storage") {
            Some(Self::Storage)
        } else if token.eq_ignore_ascii_case("discard") {
            Some(Self::Discard)
        } else if token.eq_ignore_ascii_case("trash") {
            Some(Self::Trash)
        } else if token.eq_ignore_ascii_case("open") {
            Some(Self::Open)
        } else if token.eq_ignore_ascii_case("lottery") || token.eq_ignore_ascii_case("lot") {
            Some(Self::Lottery)
        } else if token.eq_ignore_ascii_case("settings") || token.eq_ignore_ascii_case("set") {
            Some(Self::Settings)
        } else if token.eq_ignore_ascii_case("bait") {
            Some(Self::Bait)
        } else if token.eq_ignore_ascii_case("mine") || token.eq_ignore_ascii_case("m") {
            Some(Self::Mine)
        } else if token.eq_ignore_ascii_case("pay") {
            Some(Self::Pay)
        } else if token.eq_ignore_ascii_case("sell") {
            Some(Self::Sell)
        } else if token.eq_ignore_ascii_case("buy") {
            Some(Self::Buy)
        } else if token.eq_ignore_ascii_case("quests")
            || token.eq_ignore_ascii_case("quest")
            || token.eq_ignore_ascii_case("q")
        {
            Some(Self::Quests)
        } else if token.eq_ignore_ascii_case("leaderboard") || token.eq_ignore_ascii_case("lb") {
            Some(Self::Leaderboard)
        } else if token.eq_ignore_ascii_case("market") || token.eq_ignore_ascii_case("mk") {
            Some(Self::Market)
        } else if token.eq_ignore_ascii_case("trade") || token.eq_ignore_ascii_case("tr") {
            Some(Self::Trade)
        } else if token.eq_ignore_ascii_case("autominer") || token.eq_ignore_ascii_case("am") {
            Some(Self::AutoMiner)
        } else if token.eq_ignore_ascii_case("autofisher") || token.eq_ignore_ascii_case("af") {
            Some(Self::AutoFisher)
        } else if token.eq_ignore_ascii_case("clan") || token.eq_ignore_ascii_case("cl") {
            Some(Self::Clan)
        } else if token.eq_ignore_ascii_case("minigame") || token.eq_ignore_ascii_case("mg") {
            Some(Self::Minigame)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParsedTextCommand<'a> {
    pub id: CommandId,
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
        if prefix.is_empty() || input.len() < prefix.len() {
            continue;
        }
        let (head, rest) = input.split_at(prefix.len());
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
    let id = CommandId::from_token(token)?;
    Some(ParsedTextCommand { id, args })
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
