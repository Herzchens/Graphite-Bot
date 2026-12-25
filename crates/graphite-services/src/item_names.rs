//! Names of items for players, derived from their content keys.

const KINDS: [&str; 10] = [
    "alloy",
    "enchant.book",
    "equipment",
    "fishing",
    "material",
    "monster_loot",
    "orb",
    "resource",
    "rune",
    "utility",
];

/// "Iron Ore" for `resource.ore.iron`; `None` for anything that is not an item key. Equals the
/// catalog's display name where the catalog has one.
pub fn item_name(key: &str) -> Option<String> {
    let rest = KINDS
        .iter()
        .find_map(|kind| key.strip_prefix(kind)?.strip_prefix('.'))?;
    if rest.split('.').any(str::is_empty) {
        return None;
    }
    let parts: Vec<&str> = key.split('.').collect();
    Some(match parts.as_slice() {
        ["enchant", "book", "finished"] => "Enchant Book".to_owned(),
        ["rune", "soulbind"] => "SoulBind Rune".to_owned(),
        ["equipment", "armor", tier, piece, starter @ ..] => {
            let piece = match *piece {
                "chest" => "chestplate",
                "legs" => "leggings",
                piece => piece,
            };
            words(&[starter, &[tier, piece]].concat())
        }
        ["equipment", "rod", "basic", "starter"] => "Starter Fishing Rod".to_owned(),
        ["equipment", tool, tier, starter @ ..] => {
            let tool = if *tool == "rod" { "fishing_rod" } else { tool };
            words(&[starter, &[tier, tool]].concat())
        }
        ["enchant", "book", name] => words(&[name, "enchant_book"]),
        ["orb", name] => words(&[name, "orb"]),
        ["orb", kind, name] => words(&[name, kind, "orb"]),
        [
            _,
            kind @ ("ingot" | "ore" | "bait" | "fragment" | "quartz" | "material_bundle"),
            name,
        ] => words(&[name, kind]),
        ["resource", "wood", name] => words(&["wood", name]),
        [.., name] => words(&[name]),
        [] => return None,
    })
}

/// A variant's name as players read it: `DeepSea` becomes "Deep Sea".
#[must_use]
pub fn spaced(name: impl std::fmt::Debug) -> String {
    let name = format!("{name:?}");
    let mut out = String::with_capacity(name.len() + 4);
    for letter in name.chars() {
        if letter.is_ascii_uppercase() && !out.is_empty() {
            out.push(' ');
        }
        out.push(letter);
    }
    out
}

/// "Iron Ore" from `iron` and `ore`, "Giant Grouper" from `giant_grouper`.
/// Milliseconds as the seconds a player waits, rounded up to a tenth.
pub(crate) fn seconds(millis: u64) -> String {
    let tenths = millis.div_ceil(100);
    format!("{}.{}", tenths / 10, tenths % 10)
}

fn words(parts: &[&str]) -> String {
    let mut name = String::new();
    for word in parts.iter().flat_map(|part| part.split('_')) {
        if !name.is_empty() {
            name.push(' ');
        }
        let mut letters = word.chars();
        name.extend(letters.next().map(|first| first.to_ascii_uppercase()));
        name.push_str(letters.as_str());
    }
    name
}

#[cfg(test)]
mod tests {
    use super::item_name;

    #[test]
    fn irregular_names() {
        for (key, name) in [
            ("enchant.book.blank", "Blank Enchant Book"),
            ("enchant.book.finished", "Enchant Book"),
            ("orb.enchant_catalyst", "Enchant Catalyst Orb"),
            ("resource.quartz.nether", "Nether Quartz"),
            ("resource.wood.log", "Wood Log"),
            ("equipment.rod.basic.starter", "Starter Fishing Rod"),
            ("fishing.material_bundle.deep", "Deep Material Bundle"),
            ("equipment.sword.wood.starter", "Starter Wood Sword"),
        ] {
            assert_eq!(item_name(key).as_deref(), Some(name));
        }
    }
}
