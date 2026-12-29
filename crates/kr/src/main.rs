// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr`: remote control for your terminals. See `docs/architecture.md`.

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
    term::set_hook();
    // So that the version that this process runs from stays on disk as long as it does.
    update::mark_in_use();
    // `claude` or `codex` in a session, which is `kr` under that name. It takes their words as they
    // are.
    if let Some(args) = agents::claude::asked() {
        return agents::claude::launch(args);
    }
    if let Some(args) = agents::codex::asked() {
        return agents::codex::launch(args);
    }
    // `opencode` in a session, which is `kr` under that name. It takes OpenCode's words as they are.
    if let Some(args) = agents::opencode::asked() {
        return agents::opencode::launch(args);
    }
    cli::run()
}
