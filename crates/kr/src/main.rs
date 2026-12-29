// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr`: remote control for your terminals. See `docs/architecture.md`.

// Until every part is in.
#![allow(dead_code, unused_imports)]

mod agents;
mod cli;
mod hold;
mod hub;
mod link;
mod paths;
mod push;
mod setup;
mod shell;
mod system;
mod term;
mod update;
mod web;
mod window;

fn main() -> std::process::ExitCode {
    // So that the version that this process runs from stays on disk as long as it does.
    update::mark_in_use();
    cli::run()
}
