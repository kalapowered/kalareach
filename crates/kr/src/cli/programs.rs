// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr plugins`: of which programs on this computer a phone shows more than their screen, and what.
//! `kr plugins check <folder>` says what is wrong with plugin files, before they are tried or
//! sent in.
//!
//! `kr plugins --hashes` prints the modules in use as `sha256sum` does, for whoever compares them with
//! the sources, and in a release the number of its set. `kr plugins pack <folder> <out>` is for
//! release/plugins.sh.

use super::out::{self, Tone, clean, paint};
use crate::plugins::apps;
use crate::plugins::{self, Plugin, module};
use crate::setup::list as list_of;
use crate::start_files::{self, Stage};
use std::collections::BTreeSet;
use std::fmt::Write;
use std::path::Path;
use std::process::ExitCode;

pub fn run(args: &[String]) -> ExitCode {
    match args {
        [] => list(false),
        [flag] if flag == "--details" => list(true),
        [word, folder] if word == "check" => check(Path::new(folder)),
        [flag] if flag == "--hashes" => hashes(),
        [word, from, out] if word == "pack" => pack(Path::new(from), Path::new(out)),
        _ => {
            eprintln!("Type kr plugins, or kr plugins check <folder>.");
            ExitCode::from(2)
        }
    }
}

fn list(details: bool) -> ExitCode {
    let all = plugins::all();
    let all: Vec<&Plugin> = all.iter().map(|plugin| &**plugin).filter(|one| offers(one)).collect();
    print!("{}", draw(&all, &found(&all), details, out::colours()));
    if details {
        let guide = kr_brand::PLUGINS.trim_start_matches("https://");
        println!("How to write one: {guide}");
        println!("Your own go in {}.", plugins::own_folder().display());
    }
    for (file, why) in plugins::unread() {
        println!("Your {} isn't used: {}.", clean(&file), clean(why.trim()));
    }
    ExitCode::SUCCESS
}

/// The others only tell `kr` how a program behaves, and nobody misses them.
fn offers(plugin: &Plugin) -> bool {
    plugin.start.offer || plugin.shell.is_some() && plugin.interface.is_some()
}

/// What is on this computer of the programs that a phone can show more of.
#[derive(Default)]
struct Found {
    /// The ids of the plugins that are in use.
    on: BTreeSet<String>,
    /// Of those whose program isn't here.
    missing: BTreeSet<String>,
    /// Shells that a person uses and that have none of our lines yet.
    not_set_up: Vec<String>,
}

fn found(all: &[&Plugin]) -> Found {
    let mut found = Found::default();
    for plugin in all.iter().filter(|plugin| plugin.shell.is_none()) {
        // As the phone's buttons are found.
        let is_here = plugin.program.commands.iter().any(|name| apps::program(name).is_some());
        let ids = if is_here { &mut found.on } else { &mut found.missing };
        ids.insert(plugin.id.clone());
    }
    for (shell, stage) in start_files::stages() {
        match stage {
            Stage::Joins => drop(found.on.insert(shell.id().to_owned())),
            Stage::Missing => drop(found.missing.insert(shell.id().to_owned())),
            Stage::NotSetUp => found.not_set_up.push(shell.name().to_owned()),
            // It isn't in use, and there is nothing to install.
            Stage::Unused => {}
        }
    }
    // Windows has two of PowerShell.
    found.missing.retain(|id| !found.on.contains(id));
    found
}

/// What a phone shows of a program besides its screen.
fn shows(plugin: &Plugin) -> &'static str {
    if plugin.shell.is_some() {
        "your commands, aliases and buttons"
    } else if module::with_id(&plugin.id).is_none() {
        "buttons"
    } else if plugin.program.agent {
        "its conversation, its questions, and buttons"
    } else {
        "its text and buttons"
    }
}

fn draw(all: &[&Plugin], found: &Found, details: bool, colours: bool) -> String {
    let mut text = String::new();
    let of = |ids: &BTreeSet<String>| -> Vec<&Plugin> {
        all.iter().filter(|plugin| ids.contains(&plugin.id)).copied().collect()
    };
    let (here, missing) = (of(&found.on), of(&found.missing));
    let row = |text: &mut String, name: &str, width: usize, what: &str| {
        let _ = writeln!(text, "  {name:width$}  {}", paint(what, Tone::Faint, colours));
    };
    let set_up = if found.not_set_up.is_empty() {
        String::new()
    } else {
        let is = if found.not_set_up.len() == 1 { "is" } else { "are" };
        format!("{} {is} installed, but not set up. Type kr setup.\n", list_of(&found.not_set_up))
    };
    if details {
        for (title, plugins) in [("On this computer", &here), ("Not installed", &missing)] {
            if plugins.is_empty() {
                continue;
            }
            let _ = writeln!(text, "{title}\n");
            let width = plugins.iter().map(|plugin| plugin.id.chars().count()).max().unwrap_or(0);
            for plugin in plugins {
                let mut what = clean(&plugin.name);
                let commands = plugin.program.commands.join(", ");
                if !commands.is_empty() && commands != plugin.name {
                    let _ = write!(what, " ({commands})");
                }
                let _ = write!(what, ": {}", shows(plugin));
                if module::with_id(&plugin.id).is_some_and(|module| module.is_newer()) {
                    what.push_str(", newer than the one that came with kr");
                }
                row(&mut text, &plugin.id, width, &what);
            }
            text.push('\n');
        }
        text.push_str(&set_up);
        return text;
    }
    let names = |plugins: &[&Plugin]| {
        list_of(&plugins.iter().map(|plugin| clean(&plugin.name)).collect::<Vec<_>>())
    };
    let _ = writeln!(text, "For these programs, your phone shows more than the terminal:\n");
    if here.is_empty() {
        let _ =
            writeln!(text, "{}.\n\nNone of them is installed here yet.\n{set_up}", names(&missing));
        return text;
    }
    // Those with code of their own show more, and stand first.
    let (coded, plain): (Vec<&Plugin>, Vec<&Plugin>) =
        here.into_iter().partition(|plugin| module::with_id(&plugin.id).is_some());
    let width = coded.iter().map(|plugin| plugin.name.chars().count()).max().unwrap_or(0);
    for plugin in &coded {
        row(&mut text, &clean(&plugin.name), width, shows(plugin));
    }
    if !plain.is_empty() {
        let also = if coded.is_empty() { "  Buttons" } else { "\n  And buttons" };
        let _ = writeln!(text, "{also} for {}.", names(&plain));
    }
    let _ = writeln!(text, "\n{set_up}KalaReach keeps this up to date by itself.");
    if !missing.is_empty() {
        let more = missing.len();
        let _ = writeln!(
            text,
            "For {more} more that aren't installed here, type kr plugins --details."
        );
    }
    text
}

fn check(folder: &Path) -> ExitCode {
    let (count, wrong) = match plugins::check(folder) {
        Ok(found) => found,
        Err(error) => {
            println!("Couldn't read {}: {error}", folder.display());
            return ExitCode::FAILURE;
        }
    };
    for (file, why) in &wrong {
        println!("{}: {}.", clean(file), clean(why.trim()));
    }
    let files = if count == 1 { "file" } else { "files" };
    if count == 0 || !wrong.is_empty() {
        println!("{count} plugin {files}, not ready.");
        return ExitCode::FAILURE;
    }
    println!("{count} plugin {files}, all fine.");
    ExitCode::SUCCESS
}

fn hashes() -> ExitCode {
    for (id, hash) in module::hashes() {
        println!("{hash}  {id}.wasm");
    }
    if let Some(serial) = kr_plugins::SERIAL {
        println!("{serial}  SERIAL");
    }
    ExitCode::SUCCESS
}

fn pack(from: &Path, out: &Path) -> ExitCode {
    match plugins::list::pack(from, out) {
        Ok(list) => {
            println!("{list}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drawn(on: &[&str], details: bool) -> String {
        let all = plugins::all();
        let all: Vec<&Plugin> =
            all.iter().map(|plugin| &**plugin).filter(|one| offers(one)).collect();
        let ids = |of: &dyn Fn(&str) -> bool| {
            all.iter().map(|plugin| plugin.id.clone()).filter(|id| of(id)).collect()
        };
        let found = Found {
            on: ids(&|id| on.contains(&id)),
            missing: ids(&|id| !on.contains(&id) && !["fish", "sh", "cmd"].contains(&id)),
            not_set_up: vec!["fish".to_owned()],
        };
        draw(&all, &found, details, false)
    }

    #[test]
    fn what_is_here_says_what_a_phone_shows_of_it() {
        let text = drawn(&["claude", "zsh", "git", "docker"], false);
        assert!(
            text.starts_with("For these programs, your phone shows more than the terminal:\n\n")
        );
        for line in [
            "  Claude Code  its conversation, its questions, and buttons",
            "  zsh          your commands, aliases and buttons",
            "  And buttons for git and Docker.",
            "fish is installed, but not set up. Type kr setup.",
        ] {
            assert!(text.lines().any(|one| one == line), "{line}\n{text}");
        }
        assert!(!text.contains("nano"), "{text}");

        let all = drawn(&["claude"], true);
        assert!(all.contains("claude  Claude Code (claude): its conversation"), "{all}");
        assert!(all.contains("nano (nano, pico): "), "{all}");
        // Neither has a button, and nobody can install the one of another system.
        assert!(
            !["Editors", "Dolphin", "Command Prompt"].iter().any(|no| all.contains(no)),
            "{all}"
        );
    }

    #[test]
    fn with_nothing_here_it_says_what_there_is() {
        let text = drawn(&[], false);
        assert!(
            text.contains("Claude Code") && text.contains("\nNone of them is installed"),
            "{text}"
        );
    }
}
