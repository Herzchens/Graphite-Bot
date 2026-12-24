//! Typed slash options. They are put together into the words a text command takes, so both forms
//! reach the same parser and service call.

use serenity::all::{
    CommandDataOption, CommandDataOptionValue, CommandOptionType, CreateCommand,
    CreateCommandOption,
};

use crate::{CommandId, option_words};

fn option(kind: CommandOptionType, name: &str, description: &str) -> CreateCommandOption {
    CreateCommandOption::new(kind, name, description)
}

fn choices(name: &str, description: &str, values: &[&str]) -> CreateCommandOption {
    values.iter().fold(
        option(CommandOptionType::String, name, description),
        |option, value| option.add_string_choice(*value, *value),
    )
}

fn text(name: &str, description: &str) -> CreateCommandOption {
    option(CommandOptionType::String, name, description)
}

fn amount(name: &str, description: &str) -> CreateCommandOption {
    option(CommandOptionType::Integer, name, description).min_int_value(1)
}

fn flag(name: &str, description: &str) -> CreateCommandOption {
    option(CommandOptionType::Boolean, name, description)
}

fn command(name: &str, description: &str, options: Vec<CreateCommandOption>) -> CreateCommand {
    CreateCommand::new(name)
        .description(description)
        .set_options(options)
}

/// Language, difficulty and topic, for the commands that start a quiz.
pub(crate) fn quiz_options() -> Vec<CreateCommandOption> {
    let topics = graphite_services::trivia_topics();
    let topics: Vec<&str> = topics.iter().map(String::as_str).take(25).collect();
    vec![
        choices("language", "Question language", &["en", "vi"]),
        choices(
            "difficulty",
            "How hard",
            &["easy", "normal", "hard", "expert"],
        ),
        choices("topic", "Trivia topic; any by default", &topics),
    ]
}

pub(crate) fn minigame_command() -> CreateCommand {
    let mut options = vec![
        choices(
            "game",
            "Which game or room",
            &[
                "math",
                "wordle",
                "daily",
                "daily hangman",
                "daily guessr",
                "hangman",
                "typing",
                "streak",
                "guessr",
                "trivia",
                "records",
                "room",
                "bomb",
                "truths",
                "race",
                "wroom",
                "hroom",
                "relay",
                "mrush",
                "groom",
                "troom",
                "werewolf",
            ],
        ),
        text(
            "input",
            "Your move or option, such as a guess, create, join, start or leave",
        ),
    ];
    options.extend(quiz_options());
    command(
        "minigame",
        "Math Rush, Wordle, Hangman, quizzes and rooms",
        options,
    )
}

/// The commands whose words are all typed options.
pub(crate) fn typed_commands() -> Vec<CreateCommand> {
    vec![
        command(
            "forge",
            "Forge new equipment or claim finished jobs",
            vec![
                choices(
                    "action",
                    "What to do",
                    &[
                        "craft",
                        "claim",
                        "alloy",
                        "orb",
                        "portal",
                        "netherite-billet",
                        "graphite-precursor",
                        "graphite-layer",
                        "graphite-billet",
                        "promote",
                        "collect",
                    ],
                )
                .required(true),
                choices(
                    "tier",
                    "Material to craft with",
                    &[
                        "wood", "stone", "copper", "gold", "iron", "diamond", "obsidian",
                    ],
                ),
                choices(
                    "slot",
                    "Piece to craft",
                    &[
                        "pickaxe", "sword", "rod", "helmet", "chest", "legs", "boots",
                    ],
                ),
                choices(
                    "recipe",
                    "Alloy or orb to make",
                    &[
                        "bronze", "brass", "invar", "electrum", "catalyst", "normal", "special",
                    ],
                ),
                amount("count", "How many batches or orbs"),
                text("item", "Gear id to promote"),
                amount("confirm", "The exact cost shown, to craft"),
                flag("accept", "Confirm a portal, billet or promotion"),
            ],
        ),
        command(
            "repair",
            "Repair unequipped equipment, claim or cancel",
            vec![
                text("item", "Gear id"),
                choices("action", "Claim or cancel a job", &["claim", "cancel"]),
                amount("confirm", "The exact cost shown, to start"),
            ],
        ),
        command(
            "slot",
            "Try to unlock an enchant slot with a Slot Orb",
            vec![
                text("gear", "Gear id").required(true),
                choices("orb", "Slot Orb to use", &["normal", "special"]).required(true),
                amount("money", "The cost shown, to confirm"),
            ],
        ),
        command(
            "combine",
            "Combine two Enchanted Books of the same level",
            vec![
                text("first", "First book id").required(true),
                text("second", "Second book id").required(true),
                amount("extra", "Extra Activity EXP to raise the chance"),
                flag("catalyst", "Spend an Enchant Catalyst Orb"),
                amount("fee", "The Money fee shown, to confirm"),
            ],
        ),
        command(
            "enchant",
            "Apply an Enchanted Book to your gear, or remove an enchant",
            vec![
                text("gear", "Gear id").required(true),
                text("book", "Book id to apply"),
                text("remove", "Name of the enchant to remove"),
                flag("recover", "Try to get the book back"),
                amount("confirm", "Top-up or removal fee shown, to confirm"),
            ],
        ),
        command(
            "smelt",
            "Smelt ore into ingots, claim or stop",
            vec![
                choices("action", "Default: start", &["start", "claim", "stop"]),
                text("ore", "Ore item key"),
                amount("quantity", "How many to smelt"),
                choices("fuel", "Fuel to burn", &["coal", "wood"]),
            ],
        ),
        command(
            "upgrade",
            "Attempt +N on a Sword or Pickaxe",
            vec![
                text("item", "Gear id").required(true),
                amount("target", "Level shown by the quote"),
                amount("money", "Cost shown by the quote"),
                choices("orb", "Protection Orb to spend", &["low", "medium", "high"]),
            ],
        ),
        command(
            "soulbind",
            "SoulBind Netherite or Graphite equipment",
            vec![
                text("item", "Gear id").required(true),
                amount("money", "Cost shown by the quote"),
            ],
        ),
    ]
}

fn value(options: &[CommandDataOption], name: &str) -> Option<String> {
    let option = options.iter().find(|option| option.name == name)?;
    match &option.value {
        CommandDataOptionValue::String(value) => Some(value.trim().to_owned()),
        CommandDataOptionValue::Integer(value) => Some(value.to_string()),
        _ => None,
    }
}

fn set(options: &[CommandDataOption], name: &str) -> bool {
    options
        .iter()
        .any(|option| option.name == name && option.value == CommandDataOptionValue::Boolean(true))
}

/// The text-command words of a typed command; `None` for any other command. A missing value stays
/// missing, so the parser answers with the usage line.
pub(crate) fn typed_words(id: CommandId, options: &[CommandDataOption]) -> Option<String> {
    let words = |names: &[&str]| option_words(options, names);
    let value = |name: &str| value(options, name);
    let accept = if set(options, "accept") {
        " confirm"
    } else {
        ""
    };
    let prefixed =
        |word: &str, name: &str| value(name).map_or_else(String::new, |v| format!("{word} {v}"));
    Some(
        match id {
            CommandId::Forge => match value("action").as_deref() {
                Some("craft") => format!(
                    "{} {}",
                    words(&["tier", "slot"]),
                    prefixed("confirm", "confirm")
                ),
                Some(kind @ ("alloy" | "orb")) => format!("{kind} {}", words(&["recipe", "count"])),
                Some("promote") => format!("promote {}{accept}", words(&["item"])),
                Some(action @ ("claim" | "collect")) => action.to_owned(),
                Some(action) => format!("{action}{accept}"),
                None => String::new(),
            },
            CommandId::Repair => match value("action").as_deref() {
                Some("claim") => "claim".to_owned(),
                Some("cancel") => format!("cancel {}", words(&["item"])),
                _ => format!("{} {}", words(&["item"]), prefixed("confirm", "confirm")),
            },
            CommandId::Slot => words(&["gear", "orb", "money"]),
            CommandId::Combine => {
                let catalyst = if set(options, "catalyst") {
                    "catalyst"
                } else {
                    ""
                };
                format!(
                    "{} {} {catalyst} {}",
                    words(&["first", "second"]),
                    prefixed("extra", "extra"),
                    words(&["fee"])
                )
            }
            CommandId::Enchant => match value("remove") {
                Some(enchant) => {
                    let recover = if set(options, "recover") {
                        "recover"
                    } else {
                        ""
                    };
                    format!(
                        "remove {} {enchant} {recover} {}",
                        words(&["gear"]),
                        prefixed("confirm", "confirm")
                    )
                }
                None => words(&["book", "gear", "confirm"]),
            },
            CommandId::Smelt => match value("action").as_deref() {
                Some(action @ ("claim" | "stop")) => action.to_owned(),
                _ => words(&["ore", "quantity", "fuel"]),
            },
            CommandId::Upgrade => words(&["item", "target", "money", "orb"]),
            CommandId::Bind => words(&["item", "money"]),
            _ => return None,
        }
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" "),
    )
}

#[cfg(test)]
mod tests {
    use serenity::all::CommandDataOption;

    use super::{typed_commands, typed_words};
    use crate::{CommandId, parse_combine_request, parse_forge_request};

    fn options(json: serenity::json::Value) -> Vec<CommandDataOption> {
        serenity::json::from_value(json).unwrap()
    }

    #[test]
    fn typed_options_read_like_the_text_command() {
        let forge = options(serenity::json::json!([
            {"name": "action", "type": 3, "value": "craft"},
            {"name": "confirm", "type": 4, "value": 5000},
            {"name": "slot", "type": 3, "value": "rod"},
            {"name": "tier", "type": 3, "value": "copper"},
        ]));
        let words = typed_words(CommandId::Forge, &forge).unwrap();
        assert_eq!(words, "copper rod confirm 5000");
        assert!(parse_forge_request(&words).is_some());

        let book = "0190f4a0-0000-7000-8000-000000000001";
        let combine = options(serenity::json::json!([
            {"name": "first", "type": 3, "value": book},
            {"name": "second", "type": 3, "value": book},
            {"name": "catalyst", "type": 5, "value": true},
            {"name": "extra", "type": 4, "value": 10},
        ]));
        let words = typed_words(CommandId::Combine, &combine).unwrap();
        assert_eq!(words, format!("{book} {book} extra 10 catalyst"));
        assert!(parse_combine_request(&words).is_some());
    }

    #[test]
    fn typed_commands_stay_inside_discord_limits() {
        for command in typed_commands() {
            let value = serenity::json::to_value(command).unwrap();
            let options = value["options"].as_array().unwrap();
            assert!(options.len() <= 25);
            let mut optional = false;
            for option in options {
                let required = option["required"].as_bool().unwrap_or(false);
                assert!(!(required && optional), "{value}");
                optional |= !required;
                assert!(option["choices"].as_array().map_or(0, Vec::len) <= 25);
            }
        }
    }
}
