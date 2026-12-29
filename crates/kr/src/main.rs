// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr`: your terminals, on your phone. See `docs/architecture.md`.

// Until every part is in.
#![allow(dead_code, unused_imports)]

mod agents;
mod cli;
mod hold;
mod hub;
mod link;
mod paths;
mod push;
mod shell;
mod system;
mod term;
mod update;
mod window;

fn main() -> std::process::ExitCode {
    cli::run()
}
