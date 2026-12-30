// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr stop` and `kr start`: off for as long as the person wants. Sessions keep running in their
//! holders either way.

use crate::{hub, paths, setup, system, window};
use std::fmt::Write;
use std::process::ExitCode;

pub fn stop(args: &[String]) -> ExitCode {
    if let Some(refused) = refused("stop", args) {
        return refused;
    }
    if let Some(name) = hub::elsewhere() {
        eprintln!("KalaReach runs on {name}, which shares this home folder. Type kr stop there.");
        return ExitCode::FAILURE;
    }
    if system::switched_off() && !hub::runs() {
        println!("KalaReach is off already. Turn it on with kr start.");
        return ExitCode::SUCCESS;
    }
    // The mark first: from here on nothing starts it again.
    if let Err(error) = system::switch(false) {
        eprintln!("KalaReach couldn't be switched off: {error:#}");
        return ExitCode::FAILURE;
    }
    if !hub::ended() {
        // Nothing changed, so nothing says that it did.
        let _ = system::switch(true);
        let log = paths::log();
        eprintln!("KalaReach didn't stop, so it is still on. Details are in {}", log.display());
        return ExitCode::FAILURE;
    }
    // A `kr start` may have come while the old one was on its way out.
    if !system::switched_off() {
        return start(&[]);
    }
    print!("{}", off(window::running()));
    ExitCode::SUCCESS
}

pub fn start(args: &[String]) -> ExitCode {
    if let Some(refused) = refused("start", args) {
        return refused;
    }
    if !system::switched_off() && system::answers() {
        println!("KalaReach is on already.");
        return ExitCode::SUCCESS;
    }
    // One that is still on its way out would answer, and then be gone.
    if system::switched_off() {
        hub::ended();
    }
    if let Err(error) = system::switch(true).and_then(|()| system::ensure_main()) {
        eprintln!("{error:#}");
        return ExitCode::FAILURE;
    }
    println!("KalaReach is on.");
    ExitCode::SUCCESS
}

/// What `kr status` and `kr stop` say while it is off.
pub fn off(sessions: usize) -> String {
    let mut text = format!("{}\nYour phones can't reach this computer until then.\n", system::OFF);
    let _ = match sessions {
        0 => Ok(()),
        1 => writeln!(text, "\nOne session keeps running here."),
        _ => writeln!(text, "\n{sessions} sessions keep running here."),
    };
    text
}

/// Words after the command, or a `sudo` that would start a KalaReach of root's in the person's
/// folder.
fn refused(command: &str, args: &[String]) -> Option<ExitCode> {
    if !args.is_empty() {
        eprintln!("Type kr {command} on its own.");
        return Some(ExitCode::from(2));
    }
    if setup::under_sudo() {
        eprintln!("Run this again without sudo, so that KalaReach belongs to you.");
        return Some(ExitCode::FAILURE);
    }
    None
}
