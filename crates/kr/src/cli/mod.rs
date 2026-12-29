// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a person types, and what they read. Every line is for somebody who has never seen
//! KalaReach. More detail goes behind `--details`.

mod hook;
mod out;
mod phones;
mod sessions;
pub(crate) mod status;

use crate::{agents, hold, hub, setup, system, update, window};
use std::io::IsTerminal;
use std::process::ExitCode;

const HELP: &str = "\
KalaReach: remote control for your terminals.

  kr                     start a session here
  kr status              what runs here, and which phones can get in
  kr pair                add a phone
  kr remove <phone>      take a phone's access away
  kr open <session>      show a running session in this terminal
  kr close <session>     end a session and what runs in it
  kr update              get the newest version
  kr uninstall           remove KalaReach from this computer
  kr help                this list

Sessions and phones have numbers in `kr status`.
";

pub fn run() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let command = args.next();
    let rest: Vec<String> = args.collect();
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
        Some("new") => {
            system::remember_terminal();
            update::nudge();
            window::new(&rest)
        }
        Some("hook") => hook::run(&rest),
        Some("status") => status::run(&rest),
        Some("pair") => phones::pair(),
        Some("remove") => phones::remove(&rest),
        Some("open") => sessions::open(&rest),
        Some("close") => sessions::close(&rest),
        Some("update") => update::command(&rest),
        Some("selftest") => update::selftest(),
        Some("setup") => setup::run(&rest),
        Some("uninstall") => setup::uninstall(&rest),
        Some("help" | "--help" | "-h") => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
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
    // Claude Code may be typed before the main process is up.
    let _ = agents::claude::prepare();
    // Without a service that keeps it running, the first window starts the main process.
    std::thread::spawn(|| {
        let _ = system::ensure_main();
    });
}
