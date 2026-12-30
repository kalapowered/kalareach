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
mod system;
mod term;
mod update;
mod web;
mod window;

fn main() -> std::process::ExitCode {
    term::set_hook();
    // So that the version that this process runs from stays on disk as long as it does.
    update::mark_in_use();
    // `claude`, `codex` or `opencode` in a session, which is `kr` under that name. It takes their
    // words as they are.
    if let Some(args) = agents::claude::asked() {
        without_pushary();
        return agents::claude::launch(args);
    }
    if let Some(args) = agents::codex::asked() {
        without_pushary();
        return agents::codex::launch(args);
    }
    if let Some(args) = agents::opencode::asked() {
        without_pushary();
        return agents::opencode::launch(args);
    }
    #[cfg(windows)]
    system::read_codes();
    cli::run()
}

/// The hooks and plugins of Pushary would ask on the phone what KalaReach asks already. The agent
/// that we start, and what it starts, find no key and no file with one, so they do nothing. The
/// person's settings and every other program are as before. While KalaReach is off, Pushary stays:
/// it is then the only one that reaches the phone.
fn without_pushary() {
    if system::switched_off() {
        return;
    }
    // SAFETY: no other thread runs yet.
    unsafe {
        std::env::remove_var("PUSHARY_API_KEY");
        std::env::set_var("PUSHARY_CONFIG_FILE", paths::root().join("no-pushary"));
    }
}
