// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr open` and `kr close`, by the number that `kr status` shows.

use super::out::{self, clean};
use super::status;
use crate::hub::client::Main;
use crate::hub::{Listed, Status};
use crate::window;
use kr_wire::{Call, Got};
use std::process::ExitCode;

pub fn open(args: &[String]) -> ExitCode {
    let found = match find("open", args) {
        Ok((_, found)) => found,
        Err(code) => return code,
    };
    if std::env::var("KR_SESSION").is_ok_and(|mine| mine == found.session.id) {
        println!("You're in that session now.");
        return ExitCode::SUCCESS;
    }
    window::open(&found.session.id)
}

pub fn close(args: &[String]) -> ExitCode {
    let (status, found) = match find("close", args) {
        Ok(found) => found,
        Err(code) => return code,
    };
    let name = format!(
        "{} ({} in {})",
        found.number,
        status::name(&found.session),
        out::folder(&clean(&found.session.folder), &status.machine.home),
    );
    let closed = Main::start()
        .and_then(|mut main| Ok(main.call(Call::Close { session: found.session.id.clone() })?));
    match closed {
        Ok(Got::Done) => {
            println!("Closed session {name}.");
            ExitCode::SUCCESS
        }
        Ok(Got::No { failure }) => {
            eprintln!("{}", failure.text);
            ExitCode::FAILURE
        }
        _ => {
            eprintln!("Session {name} couldn't be closed. Type kr status to see if it still runs.");
            ExitCode::FAILURE
        }
    }
}

/// The session that was meant: its number, the start of its id, or its name.
fn find(command: &str, args: &[String]) -> Result<(Status, Listed), ExitCode> {
    let mut status = status::fetch().map_err(|error| {
        eprintln!("{error:#}");
        ExitCode::FAILURE
    })?;
    // All of it, so that nothing is left out unsaid: "1 2" is no session.
    let wanted = args.join(" ").trim().to_lowercase();
    if wanted.is_empty() {
        eprintln!("Name one session, for example kr {command} 1. kr status shows the numbers.");
        return Err(ExitCode::from(2));
    }
    let matches = |listed: &Listed| match wanted.parse::<u32>() {
        Ok(number) => listed.number == number,
        Err(_) => {
            listed.session.id.starts_with(&wanted)
                || status::name(&listed.session).to_lowercase() == wanted
        }
    };
    let found: Vec<usize> =
        (0..status.sessions.len()).filter(|&at| matches(&status.sessions[at])).collect();
    match found[..] {
        [one] => {
            let listed = status.sessions.swap_remove(one);
            Ok((status, listed))
        }
        [] => {
            eprintln!("There is no session {}. Type kr status to see them.", clean(&wanted));
            Err(ExitCode::FAILURE)
        }
        _ => {
            eprintln!(
                "Several sessions are called {}. Use the number from kr status.",
                clean(&wanted)
            );
            Err(ExitCode::FAILURE)
        }
    }
}
