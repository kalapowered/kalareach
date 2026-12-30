// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One plugin file, `<id>.toml`: what KalaReach knows about one program. `docs/plugins.md` in
//! kalareach-plugins says what each line means. It is data only: nothing in it runs but what a button
//! types.

use super::keys;
use super::old::Old;
use kr_plugin_api::manifest::Manifest;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::collections::BTreeSet;
use std::ops::{Deref, DerefMut};
use std::path::{Component, Path};
use toml::Value;

#[derive(Clone, Debug)]
pub struct Plugin {
    /// The name of its file.
    pub id: String,
    pub manifest: Manifest,
    /// It is in the person's own folder.
    pub own: bool,
}

impl Deref for Plugin {
    type Target = Manifest;
    fn deref(&self) -> &Manifest {
        &self.manifest
    }
}

impl DerefMut for Plugin {
    fn deref_mut(&mut self) -> &mut Manifest {
        &mut self.manifest
    }
}

/// Reads and checks one file. The error says in plain words what is wrong.
pub fn read(id: &str, text: &str) -> Result<Plugin, String> {
    // Looked at first, because a later format may not even have the same names.
    let manifest = match version(text)? {
        Some(1) => parse::<Old>(text)?.into(),
        Some(2) => parse(text)?,
        _ => return Err("this KalaReach reads files that say version = 1 or version = 2".into()),
    };
    let plugin = Plugin { id: id.to_owned(), manifest, own: false };
    check(&plugin)?;
    Ok(plugin)
}

/// What a person's own file may say. Any program of theirs can write one, an agent too, so it says
/// how a program is found, started and typed into, and nothing that is done without a tap.
const OWN: &[&str] = &["version", "name", "icon", "order", "program", "start", "button", "screen"];

/// The same for a file in the person's own folder.
pub fn read_own(id: &str, text: &str) -> Result<Plugin, String> {
    let plugin = Plugin { own: true, ..read(id, text)? };
    if plugin.version > 1 {
        let table = parse::<toml::Table>(text)?;
        let program = table.get("program").and_then(Value::as_table);
        let has = |key: &&str| program.is_some_and(|program| program.contains_key(&key[8..]));
        let more = ["program.checkouts", "program.inside", "program.parents"].into_iter().find(has);
        let odd = table.keys().map(String::as_str).find(|key| !OWN.contains(key));
        if let Some(key) = odd.or(more) {
            return Err(format!("{key} counts only in the files that come with KalaReach"));
        }
    }
    Ok(plugin)
}

fn version(text: &str) -> Result<Option<i64>, String> {
    Ok(parse::<toml::Table>(text)?.get("version").and_then(Value::as_integer))
}

fn parse<T: DeserializeOwned>(text: &str) -> Result<T, String> {
    toml::from_str(text).map_err(|error| {
        let before = error.span().and_then(|span| text.get(..span.start));
        match before {
            Some(before) => {
                format!("line {}: {}", before.matches('\n').count() + 1, error.message())
            }
            None => error.message().to_owned(),
        }
    })
}

/// The keys in a file that nothing reads. A later KalaReach may know more of them, so they don't
/// stop a plugin from loading, but a person writing one wants to hear about a slip.
pub fn unknown(text: &str) -> Vec<String> {
    let mut unknown = Vec::new();
    if version(text) == Ok(Some(1)) {
        compare::<Old>(text, &mut unknown);
    } else {
        compare::<Manifest>(text, &mut unknown);
    }
    unknown
}

/// What was read is written again: a key that is gone then was read by nothing.
fn compare<T: Serialize + DeserializeOwned>(text: &str, unknown: &mut Vec<String>) {
    let read = parse::<T>(text).ok().and_then(|read| Value::try_from(read).ok());
    if let (Ok(written), Some(read)) = (parse::<Value>(text), read) {
        lost(&written, &read, "", unknown);
    }
}

fn lost(written: &Value, read: &Value, at: &str, unknown: &mut Vec<String>) {
    match (written, read) {
        (Value::Table(written), Value::Table(read)) => {
            for (key, value) in written {
                let name = format!("{at}{key}");
                match read.get(key) {
                    Some(read) => lost(value, read, &format!("{name}."), unknown),
                    None => unknown.push(name),
                }
            }
        }
        (Value::Array(written), Value::Array(read)) => {
            for (written, read) in written.iter().zip(read) {
                lost(written, read, at, unknown);
            }
        }
        _ => {}
    }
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
    // Their names are typed into shells, compared with what runs, and one becomes the name of a file.
    let odd = |name: &String| {
        let plain = |c: char| c.is_ascii_alphanumeric() || "._+-".contains(c);
        name.is_empty() || name.starts_with('.') || !name.chars().all(plain)
    };
    let (program, start, screen) = (&plugin.program, &plugin.start, &plugin.screen);
    let kinds = plugin.shell.iter().flat_map(|shell| &shell.kinds);
    let stands_for = plugin.stand_in.iter().map(|rules| &rules.command);
    let mut names = program.commands.iter().chain(kinds.map(|kind| &kind.name)).chain(stands_for);
    let around = !program.inside.is_empty() || !program.parents.is_empty();
    let nameless = plugin.shell.is_none() && !around;
    if program.commands.is_empty() && nameless || names.clone().any(odd) {
        return Err("commands needs the plain names that the program runs under".into());
    }
    let ending = |name: &String| {
        let name = name.to_ascii_lowercase();
        [".exe", ".cmd", ".bat"].iter().any(|end| name.ends_with(end))
    };
    if plugin.stand_in.as_ref().is_some_and(|it| !program.commands.contains(&it.command)) {
        return Err("stand_in needs one of the program's commands".into());
    }
    let waits = plugin.hooks.iter().flat_map(|hooks| {
        hooks.fixed.iter().map(|fixed| &fixed.event).filter(|event| hooks.wait.contains(event))
    });
    if let Some(event) = waits.into_iter().next() {
        return Err(format!("{event} can't both wait for an answer and have a fixed one"));
    }
    if names.any(ending) {
        return Err("write the name of a Windows program without .exe".into());
    }
    // The shells' scripts read and change these variables.
    let letter = |c: char| c.is_ascii_alphabetic() || c == '_';
    let variable = |rule: &String| {
        let name = rule.split_once('=').map_or(&**rule, |(name, _)| name);
        name.starts_with(letter) && name.chars().all(|c| letter(c) || c.is_ascii_digit())
    };
    if !program.inside.iter().all(variable) {
        return Err("inside needs variables, as in NAME or NAME=value".into());
    }
    if plugin.session.hide.keys().any(|name| name.contains('=') || !variable(name)) {
        return Err("session.hide needs the names of variables".into());
    }
    // They are looked for in the whole path of what runs, where a short word may be anywhere.
    if program.packages.iter().any(|part| !part.contains(['/', '-']) || part.contains('\\')) {
        return Err("packages needs the names of folders, as in @maker/program".into());
    }
    let inside =
        |dir: &String| Path::new(dir).components().all(|c| matches!(c, Component::Normal(_)));
    if !program.folders.iter().all(inside) {
        return Err("folders needs folders of the home folder, as in .local/tool/bin".into());
    }
    let buttons = plugin.buttons.iter();
    let shown = [&plugin.name, &plugin.icon, &start.line]
        .into_iter()
        .chain(start.ask.iter().chain(start.pick.iter().flatten()))
        .chain(screen.quit.iter())
        .chain(buttons.flat_map(|button| {
            let own = [&button.name, &button.hint, &button.icon, &button.keys];
            let picks = button.pick.iter().flatten().flat_map(|one| [&one.id, &one.name]);
            own.into_iter().chain(button.ask.iter()).chain(picks)
        }));
    if shown.into_iter().any(|one| one.contains(char::is_control)) {
        return Err("a line in it has a control character: keys are written as <enter>".into());
    }
    // A start line is typed as it is, with no other braces to read.
    let picks = start.pick.as_ref().map(|pick| pick.iter().collect());
    if input("start", &start.ask, picks)? != start.line.contains("{value}") {
        return Err("start needs {value} together with ask or pick".into());
    }
    if screen.quit.as_ref().is_some_and(|quit| keys::bytes(quit, "", false).is_none()) {
        return Err("quit names a key that doesn't exist".into());
    }
    let no_key = |key: &&String| !key.is_empty() && crate::term::key_bytes(key, false).is_none();
    if screen.stop.iter().any(|key| no_key(&key)) {
        return Err("stop names a key that doesn't exist".into());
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
        let picks = button.pick.as_ref().map(|pick| pick.iter().map(|one| &one.id).collect());
        if input(id, &button.ask, picks)? != keys::takes_value(&button.keys) {
            return Err(format!("button {id} needs {{value}} together with ask or pick"));
        }
    }
    Ok(())
}

/// Whether something is asked for.
fn input(of: &str, ask: &Option<String>, pick: Option<Vec<&String>>) -> Result<bool, String> {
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
            ("version = 3\nname = 'X'\ncommands = ['x']", "version = 1"),
            ("version = 2\nname = 'X'", "commands"),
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
            (
                "version = 2\nname = 'X'\n[program]\ncommands = ['x']\nleaves = [{ hass = ['-c'] }]",
                "hass",
            ),
            (
                "version = 2\nname = 'X'\nstand_in = { command = '../x' }\n[program]\ncommands = ['x']",
                "plain names",
            ),
            ("version = 2\nname = 'X'\n[program]\ninside = ['A B=c']", "inside"),
            (
                "version = 2\nname = 'X'\n[program]\ncommands = ['x']\n[session.hide]\n'A;b' = 'c'",
                "hide",
            ),
        ];
        for (text, expected) in cases {
            let error = read("x", text).unwrap_err();
            assert!(error.contains(expected), "{text}: {error}");
        }
        // In a person's own folder.
        let own = |more: &str| read_own("x", &format!("version = 2\nname = 'X'\n{more}")).err();
        assert_eq!(own("order = 3\n[program]\ncommands = ['x']\n[screen]\nquit = 'q'"), None);
        for more in [
            "[program]\ncommands = ['x']\n[allow]\nhttp = true",
            "[program]\ncommands = ['x']\ncheckouts = ['.x']",
            "[program]\ncommands = ['x']\ninside = ['X']",
            "[program]\ncommands = ['x']\nparents = ['x']",
            "[program]\ncommands = ['x']\n[session.env]\nA = 'b'",
        ] {
            assert!(own(more).unwrap().contains("counts only in the files"), "{more}");
        }
        assert!(read("Screen", "version = 1\nname = 'X'\ncommands = ['x']").is_err());
        let button = "[[button]]\nid = 'a'\nname = 'A'\nkeys = 'a'\nkey = 'b'";
        assert_eq!(
            unknown(&format!("version = 1\nname = 'X'\ncommands = ['x']\ncurser = true\n{button}")),
            ["button.key", "curser"]
        );
        assert_eq!(
            unknown(&format!(
                "version = 2\nname = 'X'\nquit = 'q'\n[program]\ncommands = ['x']\nstay = true\n{button}"
            )),
            ["button.key", "program.stay", "quit"]
        );
    }
}
