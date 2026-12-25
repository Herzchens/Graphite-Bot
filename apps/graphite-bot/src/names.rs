//! Item names for players. Texts are written with content keys such as `resource.ore.iron`; on the
//! way out each becomes the name its catalog gives it. Commands accept both.

use std::borrow::Cow;

use graphite_services::item_name;

/// Places and slots, stored as codes.
const PLACES: [(&str, &str); 8] = [
    ("ARMOR_HELMET", "Helmet"),
    ("ARMOR_CHEST", "Chestplate"),
    ("ARMOR_LEGS", "Leggings"),
    ("ARMOR_BOOTS", "Boots"),
    ("FISHING_ROD", "Fishing Rod"),
    ("TOOL_LOCKER", "Tool Locker"),
    ("ITEM_BAG", "Item Bag"),
    ("CATCH_BAG", "Catch Bag"),
];

/// Replaces every item key and place in a text by its name.
pub(crate) fn readable(text: &str) -> Cow<'_, str> {
    let mut named = keys(text);
    if named.contains('_') {
        for (code, name) in PLACES {
            if named.contains(code) {
                named = Cow::Owned(named.replace(code, name));
            }
        }
    }
    named
}

fn keys(text: &str) -> Cow<'_, str> {
    let key_char = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.';
    let mut out = String::new();
    let (mut done, mut at) = (0, 0);
    while let Some(start) = text[at..].find(key_char).map(|found| at + found) {
        let end = text[start..]
            .find(|c| !key_char(c))
            .map_or(text.len(), |length| start + length);
        at = end;
        // Part of a longer word, a path or an address.
        let joined = |c: char| c.is_alphanumeric() || matches!(c, '/' | '-' | ':' | '@');
        if text[..start].chars().next_back().is_some_and(joined)
            || text[end..]
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || c == '/')
        {
            continue;
        }
        // A full stop may end the sentence.
        let key = text[start..end].trim_end_matches('.');
        if let Some(name) = item_name(key) {
            out.push_str(&text[done..start]);
            out.push_str(&name);
            done = start + key.len();
        }
    }
    if done == 0 {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[done..]);
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::readable;

    #[test]
    fn keys_become_names_wherever_they_stand() {
        for (text, wanted) in [
            ("Sold resource.stone x5", "Sold Stone x5"),
            (
                "Received 3 x `resource.ingot.copper` and 2 AEXP.",
                "Received 3 x `Copper Ingot` and 2 AEXP.",
            ),
            ("You lack fishing.bait.school.", "You lack School Bait."),
            (
                "equipment.armor.leather.chest.starter, equipment.rod.wood",
                "Starter Leather Chestplate, Wood Fishing Rod",
            ),
            ("Đã bán resource.gem.jade", "Đã bán Jade"),
            (
                "Equipped equipment.sword.iron in ARMOR_HELMET.",
                "Equipped Iron Sword in Helmet.",
            ),
        ] {
            assert_eq!(readable(text), wanted);
        }
    }

    #[test]
    fn other_text_stays_as_it_is() {
        for text in [
            "",
            "Use fishing. Then rest.",
            "resource..stone",
            "https://example.com/fishing.html",
            "material",
            "my_resource.stone",
            "1.5 kg",
        ] {
            assert_eq!(readable(text), text, "{text}");
        }
    }
}
