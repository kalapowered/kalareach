// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr plugins`: which plugins are on, because their program is on this computer, and what each
//! brings. `kr plugins check <folder>` says what is wrong with plugin files, before they are tried or
//! sent in.
//!
//! `kr plugins --hashes` prints the modules in use as `sha256sum` does, for whoever compares them with
//! the sources, and in a release the number of its set. `kr plugins pack <folder> <out>` is for
//! release/plugins.sh.

use super::out::{self, Tone, clean, paint};
use super::status;
use crate::plugins::{self, Plugin, module};
use crate::{shell, system};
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
    let all: Vec<_> = plugins::all().iter().filter(|plugin| offers(plugin)).cloned().collect();
    // Nobody looks for programs while KalaReach is off.
    let on = if system::switched_off() { Err(system::OFF.to_owned()) } else { on() };
    let on = on.unwrap_or_else(|why| {
        println!("{why}\n");
        BTreeSet::new()
    });
    let all: Vec<&Plugin> = all.iter().map(|plugin| &**plugin).collect();
    print!("{}", draw(&all, &on, details, out::colours()));
    println!("\nTo try your own, put a file in {}.", plugins::own_folder().display());
    for (file, why) in plugins::unread() {
        println!("{} there isn't used: {}.", out::clean(&file), out::clean(why.trim()));
    }
    ExitCode::SUCCESS
}

/// The others only tell `kr` how a program behaves, and nobody misses them.
fn offers(plugin: &Plugin) -> bool {
    plugin.start.offer || plugin.shell.is_some() && plugin.interface.is_some()
}

/// The ids of those whose program is here.
fn on() -> Result<BTreeSet<String>, String> {
    let status = status::fetch().map_err(|error| format!("{error:#}"))?;
    let (shells, _) = shell::wanted(None);
    let shells = shells.iter().map(|start| start.shell.id().to_owned());
    Ok(status.apps.into_iter().map(|app| app.id).chain(shells).collect())
}

/// What a plugin adds to its program on a phone.
fn brings(plugin: &Plugin) -> &'static str {
    if plugin.shell.is_some() {
        "your commands, aliases and buttons"
    } else if module::with_id(&plugin.id).is_none() {
        "buttons"
    } else if plugin.program.agent {
        "the conversation, its questions and buttons"
    } else {
        "its text and buttons"
    }
}

fn draw(all: &[&Plugin], on: &BTreeSet<String>, details: bool, colours: bool) -> String {
    let mut text = String::new();
    let (here, others): (Vec<&Plugin>, Vec<&Plugin>) =
        all.iter().partition(|plugin| on.contains(&plugin.id));
    let row = |text: &mut String, name: &str, width: usize, what: &str| {
        let _ = writeln!(text, "  {name:width$}  {}", paint(what, Tone::Faint, colours));
    };
    if details {
        for (title, plugins) in [("In use on this computer", &here), ("Ready", &others)] {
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
                let _ = write!(what, ": {}", brings(plugin));
                if module::with_id(&plugin.id).is_some_and(|module| module.is_newer()) {
                    what.push_str(", newer than this kr");
                }
                row(&mut text, &plugin.id, width, &what);
            }
            text.push('\n');
        }
        text.push_str("KalaReach keeps them up to date by itself.\n");
        return text;
    }
    let names = |plugins: &[&Plugin]| {
        plugins.iter().map(|plugin| clean(&plugin.name)).collect::<Vec<_>>().join(", ")
    };
    if here.is_empty() {
        let _ = writeln!(text, "There are plugins for these programs:");
        let _ = writeln!(text, "{}.", names(&others));
        return text;
    }
    let _ = writeln!(text, "Plugins in use on this computer\n");
    // Those with code of their own bring more, and stand first.
    let (coded, plain): (Vec<&Plugin>, Vec<&Plugin>) =
        here.into_iter().partition(|plugin| module::with_id(&plugin.id).is_some());
    let width = coded.iter().map(|plugin| plugin.name.chars().count()).max().unwrap_or(0);
    for plugin in &coded {
        row(&mut text, &clean(&plugin.name), width, brings(plugin));
    }
    if !plain.is_empty() {
        let _ = writeln!(text, "\n  Buttons for {}.", names(&plain));
    }
    let more = others.len();
    let _ = writeln!(
        text,
        "\n{more} more switch on when you install their program. kr plugins --details names them.\n\
         KalaReach keeps them up to date by itself."
    );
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
    for (id, why) in &wrong {
        println!("{}.toml: {}", out::clean(id), out::clean(why.trim()));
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
        let on = on.iter().map(|id| (*id).to_owned()).collect();
        draw(&all, &on, details, false)
    }

    #[test]
    fn what_is_on_says_what_it_brings() {
        let text = drawn(&["claude", "zsh", "git", "docker"], false);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "Plugins in use on this computer");
        assert!(
            text.contains("\n  Claude Code  the conversation, its questions and buttons\n"),
            "{text}"
        );
        assert!(text.contains("\n  zsh          your commands, aliases and buttons\n"), "{text}");
        assert!(text.contains("\n  Buttons for git, Docker.\n"), "{text}");
        assert!(text.contains(" more switch on when you install their program"), "{text}");
        assert!(!text.contains("nano"), "{text}");

        let all = drawn(&["claude"], true);
        assert!(all.contains("claude  Claude Code (claude): the conversation"), "{all}");
        assert!(all.contains("Ready"), "{all}");
        assert!(all.contains("nano (nano, pico): "), "{all}");
    }

    #[test]
    fn with_nothing_here_it_says_what_there_is() {
        let text = drawn(&[], false);
        assert!(text.starts_with("There are plugins for these programs:\n"));
        assert!(text.contains("Claude Code"), "{text}");
    }
}
