//! What changed in a configuration file the run placed: the names of the keys, never a value.
//!
//! The run reads each file it placed back before every start of the agent, and a file whose bytes
//! differ stops the case. The file is as the agent left it and holds the agent's own values, so the
//! failure says which keys came or went and which changed, and shows no value: the values are
//! compared in memory and dropped.

use std::collections::BTreeMap;
use std::path::Path;

use kr_e2e_m1b::run::Run;
use toml_edit::{DocumentMut, Item, Value};

/// How many key names one list of the failure keeps before it counts the rest.
const NAMES_KEPT: usize = 12;

/// [`Run::placed_as_it_was`] for the file at `place`, which the run placed with the text `kept`:
/// where its bytes differ, the failure also names the keys added, removed and changed
/// ([`keys_changed`]).
///
/// # Errors
///
/// Returns why the file is not as it was placed.
pub fn as_placed(run: &Run, place: &Path, kept: &str) -> Result<(), String> {
    run.placed_as_it_was(place).map_err(|why| {
        match run
            .read_placed(place)
            .ok()
            .and_then(|now| keys_changed(kept, &now))
        {
            Some(change) => format!("{why}; {change}"),
            None => why,
        }
    })
}

/// What the bytes `now` change in the configuration text `placed`, by key name: the keys added, the
/// keys removed and the keys whose value changed, and no value. `None` where the bytes are those of
/// `placed`.
#[must_use]
pub fn keys_changed(placed: &str, now: &[u8]) -> Option<String> {
    if placed.as_bytes() == now {
        return None;
    }
    let (Some(before), Some(after)) = (
        keys_of(placed),
        std::str::from_utf8(now).ok().and_then(keys_of),
    ) else {
        return Some("the file now is not TOML, so no key is named".to_owned());
    };
    let added: Vec<&String> = after
        .keys()
        .filter(|key| !before.contains_key(*key))
        .collect();
    let removed: Vec<&String> = before
        .keys()
        .filter(|key| !after.contains_key(*key))
        .collect();
    let changed: Vec<&String> = before
        .iter()
        .filter(|(key, value)| after.get(*key).is_some_and(|other| other != *value))
        .map(|(key, _)| key)
        .collect();
    Some(format!(
        "keys added: {}; keys removed: {}; keys whose value changed: {}; no value is shown",
        named(&added),
        named(&removed),
        named(&changed)
    ))
}

/// The key names of one list, within [`NAMES_KEPT`], or `none`.
fn named(keys: &[&String]) -> String {
    if keys.is_empty() {
        return "none".to_owned();
    }
    let kept: Vec<&str> = keys
        .iter()
        .take(NAMES_KEPT)
        .map(|key| key.as_str())
        .collect();
    match keys.len().checked_sub(NAMES_KEPT) {
        Some(more) if more > 0 => format!("{} and {more} more", kept.join(", ")),
        _ => kept.join(", "),
    }
}

/// Each key of a configuration text that holds a value, by its dotted name, with the text of that
/// value. The values stay in memory for the comparison and are never shown. `None` where the text is
/// not TOML.
fn keys_of(text: &str) -> Option<BTreeMap<String, String>> {
    let document = text.parse::<DocumentMut>().ok()?;
    let mut keys = BTreeMap::new();
    for (key, item) in document.iter() {
        collect(item, &name_of("", key), &mut keys);
    }
    Some(keys)
}

/// The name of the key `key` below the table named `parent`.
fn name_of(parent: &str, key: &str) -> String {
    let plain = !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    let key = if plain {
        key.to_owned()
    } else {
        format!("{key:?}")
    };
    if parent.is_empty() {
        key
    } else {
        format!("{parent}.{key}")
    }
}

/// Adds the keys of `item`, named `name`, to `keys`: a table is walked, a value is kept as text.
fn collect(item: &Item, name: &str, keys: &mut BTreeMap<String, String>) {
    match item {
        Item::Table(table) => {
            for (key, child) in table {
                collect(child, &name_of(name, key), keys);
            }
        }
        Item::ArrayOfTables(tables) => {
            for (index, table) in tables.iter().enumerate() {
                for (key, child) in table {
                    collect(child, &name_of(&format!("{name}[{index}]"), key), keys);
                }
            }
        }
        Item::Value(value) => collect_value(value, name, keys),
        Item::None => {}
    }
}

/// [`collect`] for a value: an inline table is walked like a table.
fn collect_value(value: &Value, name: &str, keys: &mut BTreeMap<String, String>) {
    match value {
        Value::InlineTable(table) => {
            for (key, child) in table {
                collect_value(child, &name_of(name, key), keys);
            }
        }
        other => {
            keys.insert(name.to_owned(), other.clone().decorated("", "").to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLACED: &str = "approval_policy = \"on-request\"\ntui.show_tooltips = false\n\
                          projects = {\"/run/w\"={trust_level=\"untrusted\"}}\n";

    #[test]
    fn a_key_the_agent_added_is_named_and_its_value_is_not_shown() {
        let now = format!("{PLACED}tui.screen_reader_detection_done = true\n");
        let said = keys_changed(PLACED, now.as_bytes()).expect("the bytes differ");
        assert!(
            said.contains("keys added: tui.screen_reader_detection_done;"),
            "{said}"
        );
        assert!(said.contains("keys removed: none;"), "{said}");
        assert!(said.contains("keys whose value changed: none;"), "{said}");
        assert!(!said.contains("true"), "{said}");
    }

    #[test]
    fn a_key_the_agent_removed_or_changed_is_named_and_neither_value_is_shown() {
        let now = "approval_policy = \"never-asked-for\"\n\
                   projects = {\"/run/w\"={trust_level=\"trusted\"}}\n";
        let said = keys_changed(PLACED, now.as_bytes()).expect("the bytes differ");
        assert!(said.contains("keys added: none;"), "{said}");
        assert!(said.contains("keys removed: tui.show_tooltips;"), "{said}");
        assert!(
            said.contains(
                "keys whose value changed: approval_policy, projects.\"/run/w\".trust_level;"
            ),
            "{said}"
        );
        for value in [
            "never-asked-for",
            "on-request",
            "untrusted",
            "trusted",
            "false",
        ] {
            assert!(!said.contains(value), "{value}: {said}");
        }
    }

    #[test]
    fn bytes_that_are_the_placed_text_change_nothing() {
        assert_eq!(keys_changed(PLACED, PLACED.as_bytes()), None);
    }

    #[test]
    fn only_the_layout_changed_names_no_key() {
        let now = format!("# a comment\n{PLACED}");
        let said = keys_changed(PLACED, now.as_bytes()).expect("the bytes differ");
        assert_eq!(
            said,
            "keys added: none; keys removed: none; keys whose value changed: none; no value is \
             shown"
        );
    }

    #[test]
    fn a_file_that_is_not_toml_names_no_key_and_quotes_nothing() {
        let said = keys_changed(PLACED, b"approval_policy = \"secret-text").expect("it differs");
        assert_eq!(said, "the file now is not TOML, so no key is named");
        let said = keys_changed(PLACED, &[0xff, 0xfe]).expect("it differs");
        assert_eq!(said, "the file now is not TOML, so no key is named");
    }

    #[test]
    fn a_long_list_is_cut_and_the_rest_is_counted() {
        let now: String = (0..15)
            .map(|index| format!("added_{index:02} = 1\n"))
            .collect();
        let said = keys_changed("", now.as_bytes()).expect("the bytes differ");
        assert!(
            said.contains("added_11 and 3 more; keys removed: none;"),
            "{said}"
        );
        assert!(!said.contains("added_12"), "{said}");
    }
}
