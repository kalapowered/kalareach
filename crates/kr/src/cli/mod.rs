// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a person types, and what they read. Every line is for somebody who has never seen
//! KalaReach. More detail goes behind `--details`.

mod account;
mod aliases;
mod hook;
mod hook_rules;
mod licences;
mod out;
mod phones;
mod programs;
mod sessions;
pub(crate) mod status;
mod switch;

use crate::{hold, hub, plugins, setup, system, update, window};
use std::io::IsTerminal;
use std::process::ExitCode;

const HELP: &str = "\
KalaReach: reach your terminals from anywhere.
Open source. End-to-end encrypted. No SSH, no VPN, no account.

  kr                     start a session here
  kr status              what runs here, and which phones can get in
  kr status --details    the same, with ids, sizes and where the log is
  kr pair                add a phone
  kr sign-in             sign in, and this computer shows up on your phone
  kr sign-out            sign this computer out
  kr remove <phone>      remove a phone
  kr open <session>      show a running session in this terminal
  kr close <session>     end a session and what runs in it
  kr stop                switch KalaReach off; open sessions keep running
  kr start               switch KalaReach on again
  kr update              get the newest version
  kr plugins             the programs that your phone has buttons for
  kr uninstall           remove KalaReach from this computer
  kr licences            the licences of KalaReach and of what is in it
  kr help                this list

A session is a terminal. Close its window and what runs in it goes on.
kr status shows the number of each session and phone.
";

/// The commands of `kr` itself.
pub const OWN: &[&str] = &[
    "--help",
    "--version",
    "-V",
    "-h",
    "aliases",
    "close",
    "help",
    "hold",
    "hook",
    "licences",
    "main",
    "new",
    "open",
    "pair",
    "plugins",
    "remove",
    "selftest",
    "setup",
    "sign-in",
    "sign-out",
    "start",
    "status",
    "stop",
    "uninstall",
    "update",
    "version",
    "window",
];

pub fn run() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let command = args.next();
    let rest: Vec<String> = args.collect();
    // Asking what a command does must never do it.
    if let Some(about) = asked_about(command.as_deref(), &rest) {
        if system::switched_off() {
            println!("{}\n", system::OFF);
        }
        print!("{}", help(about));
        return ExitCode::SUCCESS;
    }
    match command.as_deref() {
        None => match window::from_lines() {
            Some(args) => {
                prepare();
                window::run(&args)
            }
            None => bare(),
        },
        Some("main") => hub::main(),
        Some("hold") => hold::run(),
        Some("window") => {
            prepare();
            window::run(&rest)
        }
        Some("new") => window::new(&rest),
        Some("hook") => hook::run(&rest),
        Some("aliases") => aliases::run(&rest),
        Some("status") => status::run(&rest),
        Some("pair") => phones::pair(),
        Some("sign-in") => account::sign_in(&rest),
        Some("sign-out") => account::sign_out(),
        Some("remove") => phones::remove(&rest),
        Some("open") => sessions::open(&rest),
        Some("close") => sessions::close(&rest),
        Some("stop") => switch::stop(&rest),
        Some("start") => switch::start(&rest),
        Some("update") => update::command(&rest),
        Some("plugins") => programs::run(&rest),
        Some("licences") => licences::run(),
        Some("selftest") => update::selftest(),
        Some("setup") => setup::run(&rest),
        Some("uninstall") => setup::uninstall(&rest),
        Some("version" | "--version" | "-V") => {
            println!("kr {}{}", update::VERSION, update::FROM_SOURCE);
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!(
                "kr has no command \"{}\". Type kr help to see the ones it has.",
                out::clean(other)
            );
            ExitCode::from(2)
        }
    }
}

/// Whether help is wanted, and about which command. `--help` after `--` is for another program.
fn asked_about<'a>(command: Option<&'a str>, rest: &'a [String]) -> Option<Option<&'a str>> {
    let flag = |arg: &str| matches!(arg, "--help" | "-h");
    let command = command?;
    if command == "help" || flag(command) {
        return Some(rest.first().map(String::as_str));
    }
    let mut ours = rest.iter().take_while(|arg| *arg != "--");
    ours.any(|arg| flag(arg)).then_some(Some(command))
}

/// The lines of the list that are about this command, or else the whole list.
fn help(command: Option<&str>) -> String {
    if command == Some("update") {
        return format!("{}\n", update::HELP);
    }
    let about: String = HELP
        .lines()
        .filter_map(|line| line.strip_prefix("  "))
        .filter(|line| {
            line.strip_prefix("kr ").is_some_and(|rest| rest.split(' ').next() == command)
        })
        .map(|line| format!("{line}\n"))
        .collect();
    if about.is_empty() { HELP.to_owned() } else { about }
}

/// `kr` alone.
fn bare() -> ExitCode {
    let terminal = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    if window::inside() || !terminal {
        update::nudge();
        return status::run(&[]);
    }
    prepare();
    window::here()
}

/// What a window does beside showing its session. Nobody waits for it.
fn prepare() {
    system::remember_terminal();
    update::nudge();
    // A program that needs them may be typed before the main process is up.
    let _ = plugins::files::write();
    // Without a service that keeps it running, the first window starts the main process. Not the
    // window of a new version's own test: that one has a main process of its own, and one that is
    // started here would outlive the test.
    if std::env::var_os(update::IN_SELFTEST).is_none() {
        std::thread::spawn(|| {
            let _ = system::ensure_main();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::OWN;

    /// One that is missing there could be taken by a plugin.
    #[test]
    fn every_command_is_known_as_ours() {
        let arms =
            include_str!("mod.rs").lines().filter_map(|line| line.trim().strip_prefix("Some(\""));
        let words = arms
            .filter_map(|arm| arm.split_once("\") =>"))
            .flat_map(|(words, _)| words.split("\" | \""));
        let words: Vec<&str> = words.collect();
        assert!(words.len() > 20 && words.contains(&"--version"), "{words:?}");
        assert_eq!(words.iter().find(|word| !OWN.contains(word)), None);
    }
}
