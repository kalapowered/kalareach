// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr`: reach your terminals from anywhere. See `docs/architecture.md`.

// First, for every part below.
#[macro_use]
mod print;

mod agents;
mod change;
mod cli;
mod hold;
mod hub;
mod link;
mod paths;
mod plugins;
mod push;
mod really;
mod setup;
mod shell;
mod shells;
mod stand_in;
mod system;
mod term;
mod update;
mod web;
mod window;

fn main() -> std::process::ExitCode {
    term::set_hook();
    // So that the version that this process runs from stays on disk as long as it does.
    update::mark_in_use();
    // A program in a session that a plugin stands in for, which is `kr` under that name. It takes
    // its words as they are.
    if let Some((launch, args)) = agents::asked() {
        return launch(args);
    }
    #[cfg(windows)]
    system::read_codes();
    cli::run()
}
