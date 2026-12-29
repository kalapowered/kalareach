// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One plugin file, `<id>.toml`: what KalaReach knows about one program. `docs/plugins.md` says
//! what each line means. It is data only: nothing in it runs but what a button types.

use super::keys;
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Clone, Debug, Deserialize)]
pub struct Plugin {
    /// The name of its file.
    #[serde(skip)]
    pub id: String,
    pub name: String,
    /// The names the program runs under.
    pub commands: Vec<String>,
    /// The picture on its Start button.
    #[serde(default = "start_icon")]
    pub icon: String,
    /// A coding agent, so it comes first.
    #[serde(default)]
    pub agent: bool,
    /// While it runs, the session is this program. `docker` only runs commands.
    #[serde(default = "yes")]
    pub stays: bool,
    /// What the Start button types. `{command}` is the program.
    #[serde(default = "plain_start")]
    pub start: String,
    /// The Start button asks for a line first, or offers choices, which go where `{value}` is.
    pub ask: Option<String>,
    pub pick: Option<Vec<String>>,
    #[serde(default)]
    pub submit: Submit,
    /// A tap may move the cursor.
    #[serde(default = "yes")]
    pub cursor: bool,
    /// The keys that leave the program.
    pub quit: Option<String>,
    /// Where its button stands. Lower comes first.
    #[serde(default = "last")]
    pub order: u32,
    #[serde(default, rename = "button")]
    pub buttons: Vec<Button>,
}

/// What happens to the text that a person sends.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Submit {
    /// It is typed and Enter is pressed.
    #[default]
    Line,
    /// It is typed as it is, for editors and programs that take single keys.
    Text,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Button {
    /// Phones keep what a person pinned by it, so it never changes.
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub hint: String,
    #[serde(default)]
    pub icon: String,
    pub keys: String,
    pub ask: Option<String>,
    pub pick: Option<Vec<String>>,
}

fn start_icon() -> String {
    "start".to_owned()
}

fn yes() -> bool {
    true
}

fn plain_start() -> String {
    "{command}".to_owned()
}

fn last() -> u32 {
    100
}

const VERSION: u32 = 1;

/// Reads and checks one file. The error says in plain words what is wrong.
pub fn read(id: &str, text: &str) -> Result<Plugin, String> {
    let said = |error: toml::de::Error| {
        let before = error.span().and_then(|span| text.get(..span.start));
        match before {
            Some(before) => {
                format!("line {}: {}", before.matches('\n').count() + 1, error.message())
            }
            None => error.message().to_owned(),
        }
    };
    // Looked at first, because a later format may not even have the same names.
    let version = text.parse::<toml::Table>().map_err(said)?.remove("version");
    if version != Some(toml::Value::Integer(VERSION.into())) {
        return Err(format!("this KalaReach reads files that say version = {VERSION}"));
    }
    let mut plugin: Plugin = toml::from_str(text).map_err(said)?;
    plugin.id = id.to_owned();
    check(&plugin)?;
    Ok(plugin)
}

/// The keys in a file that nothing reads. A later KalaReach may know more of them, so they don't
/// stop a plugin from loading, but a person writing one wants to hear about a slip.
pub fn unknown(text: &str) -> Vec<String> {
    const TOP: &[&str] = &[
        "version", "name", "commands", "icon", "agent", "stays", "start", "ask", "pick", "submit",
        "cursor", "quit", "order", "button",
    ];
    const BUTTON: &[&str] = &["id", "name", "hint", "icon", "keys", "ask", "pick"];
    let Ok(table) = text.parse::<toml::Table>() else { return Vec::new() };
    let mut unknown: Vec<String> =
        table.keys().filter(|key| !TOP.contains(&key.as_str())).cloned().collect();
    let buttons = table.get("button").and_then(toml::Value::as_array);
    for button in buttons.into_iter().flatten().filter_map(toml::Value::as_table) {
        let odd = button.keys().filter(|key| !BUTTON.contains(&key.as_str()));
        unknown.extend(odd.map(|key| format!("button.{key}")));
    }
    unknown
}

/// Ids go into the names of buttons and files.
pub fn is_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 32
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn check(plugin: &Plugin) -> Result<(), String> {
    if !is_id(&plugin.id) {
        return Err("the file needs a name of small letters, digits and hyphens".into());
    }
    // The buttons of the shell and of a screen have names that start with these.
    if ["screen", "shell", "start"].contains(&plugin.id.as_str()) {
        return Err("KalaReach uses the names screen, shell and start itself".into());
    }
    if plugin.name.trim().is_empty() || plugin.name.chars().count() > 40 {
        return Err("name is empty or longer than 40 letters".into());
    }
    // Their names are typed into shells and compared with what runs.
    let odd = |command: &String| {
        let plain = |c: char| c.is_ascii_alphanumeric() || "._+-".contains(c);
        command.is_empty() || !command.chars().all(plain)
    };
    if plugin.commands.is_empty() || plugin.commands.iter().any(odd) {
        return Err("commands needs the plain names that the program runs under".into());
    }
    let ending = |command: &String| {
        let command = command.to_ascii_lowercase();
        [".exe", ".cmd", ".bat"].iter().any(|end| command.ends_with(end))
    };
    if plugin.commands.iter().any(ending) {
        return Err("write the name of a Windows program without .exe".into());
    }
    let buttons = plugin.buttons.iter();
    let shown = [&plugin.name, &plugin.icon, &plugin.start]
        .into_iter()
        .chain(plugin.ask.iter().chain(plugin.pick.iter().flatten()))
        .chain(plugin.quit.iter())
        .chain(buttons.flat_map(|button| {
            let own = [&button.name, &button.hint, &button.icon, &button.keys];
            own.into_iter().chain(button.ask.iter().chain(button.pick.iter().flatten()))
        }));
    if shown.into_iter().any(|one| one.contains(char::is_control)) {
        return Err("a line in it has a control character: keys are written as <enter>".into());
    }
    // A start line is typed as it is, with no other braces to read.
    if input("start", &plugin.ask, &plugin.pick)? != plugin.start.contains("{value}") {
        return Err("start needs {value} together with ask or pick".into());
    }
    if plugin.quit.as_ref().is_some_and(|quit| keys::bytes(quit, "", false).is_none()) {
        return Err("quit names a key that doesn't exist".into());
    }
    let mut ids = BTreeSet::new();
    for button in &plugin.buttons {
        let id = &button.id;
        if !is_id(id) {
            return Err(format!("button id {id:?} needs small letters, digits and hyphens"));
        }
        if !ids.insert(id) {
            return Err(format!("two buttons have the id {id}"));
        }
        if button.name.trim().is_empty() {
            return Err(format!("button {id} has no name"));
        }
        if keys::bytes(&button.keys, "", false).is_none() {
            return Err(format!("button {id} names a key that doesn't exist"));
        }
        if input(id, &button.ask, &button.pick)? != keys::takes_value(&button.keys) {
            return Err(format!("button {id} needs {{value}} together with ask or pick"));
        }
    }
    Ok(())
}

/// Whether something is asked for.
fn input(of: &str, ask: &Option<String>, pick: &Option<Vec<String>>) -> Result<bool, String> {
    match (ask, pick) {
        (Some(_), Some(_)) => Err(format!("{of} has both ask and pick")),
        (_, Some(pick)) if pick.is_empty() => Err(format!("{of} has nothing to pick")),
        // The apps tell choices apart by their words.
        (_, Some(pick)) if pick.iter().collect::<BTreeSet<_>>().len() < pick.len() => {
            Err(format!("{of} offers a choice twice"))
        }
        (ask, pick) => Ok(ask.is_some() || pick.is_some()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_is_wrong() {
        let cases = [
            ("name = 'X'\ncommands = ['x']", "version = 1"),
            ("version = 2\nname = 'X'\ncommands = ['x']", "version = 1"),
            ("version = 1\nname = 'X'", "commands"),
            ("version = 1\nname = 'X'\ncommands = ['/bin/x']", "plain names"),
            ("version = 1\nname = 'X'\ncommands = ['x']\nquit = '<nokey>'", "quit"),
            ("version = 1\nname = 'X'\ncommands = ['x']\nstart = 'x {value}'", "ask or pick"),
            ("version = 1\nname = 'X'\ncommands = ['x']\nstart = 'x {{value}'", "ask or pick"),
            ("version = 1\nname = 'X'\ncommands = ['x.exe']", "without .exe"),
            ("version = 1\nname = 'X'\ncommands = ['x;y']", "plain names"),
            ("version = 1\nname = \"X\\u001b\"\ncommands = ['x']", "control character"),
            ("version = 1\nname = 'X'\ncommands = ['x']\n[button]", "line 4: "),
            (
                "version = 1\nname = 'X'\ncommands = ['x']\n[[button]]\nid = 'a'\nname = 'A'\nkeys = '<up'",
                "key",
            ),
        ];
        for (text, expected) in cases {
            let error = read("x", text).unwrap_err();
            assert!(error.contains(expected), "{text}: {error}");
        }
        assert!(read("Screen", "version = 1\nname = 'X'\ncommands = ['x']").is_err());
        assert_eq!(
            unknown("name = 'X'\ncurser = true\n[[button]]\nkey = 'a'"),
            ["curser", "button.key"]
        );
    }
}
