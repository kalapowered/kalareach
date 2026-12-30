// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Codex, through a private app server.
//!
//! `codex` in a session runs `kr codex` (`run`), which stands in ([`crate::stand_in`]). It starts an
//! app server of its own and the Codex screen, and stands between them (`relay`). The main process
//! joins it over a local socket (`link`), may come and go, and turns what the server says into the
//! session's conversation (`follow`). What a person does on a phone goes the same way back (`act`).

mod act;
pub(super) mod args;
mod asks;
mod follow;
mod held;
mod items;
mod link;
pub mod menus;
mod palette;
mod relay;
mod run;
mod sandbox;
mod shared;
mod waiting;

pub use args::alone_for;
pub use link::NAME;

use crate::hub::{Cx, Done};
use crate::term::{Marked, View};
use kr_wire::{Got, When, Why};
use shared::{Seen, Shared};
use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;

/// How long a button may keep the session waiting.
const PATIENCE: Duration = Duration::from_secs(5);

/// Runs Codex in this terminal, with us in between where that works.
pub fn launch(args: Vec<OsString>) -> ExitCode {
    run::launch(args)
}

/// What a person sends, on its way to Codex.
enum Say {
    Words {
        text: String,
        files: Vec<String>,
        when: When,
        done: Done,
    },
    /// "Send" on a message that a stop held back.
    Held {
        id: String,
        done: Done,
    },
}

/// Whether a command line starts Codex's screen: "codex", "codex resume", the shim by its path.
/// What the line says after the program isn't read for more than a subcommand without a screen.
pub fn starts(line: &str) -> bool {
    let line = line.trim_start().trim_start_matches("& ");
    let mut chars = line.chars();
    // A path with a space in it is quoted.
    let (word, rest) = match chars.next() {
        Some(quote @ ('\'' | '"')) => chars.as_str().split_once(quote).unwrap_or((line, "")),
        _ => line.split_once(char::is_whitespace).unwrap_or((line, "")),
    };
    let name = Path::new(word).file_stem();
    name.is_some_and(|name| name.eq_ignore_ascii_case("codex"))
        && rest.split_whitespace().next().is_none_or(|word| !args::has_no_screen(word))
}

/// The module while Codex is in front.
pub struct Codex {
    shared: Arc<Shared>,
    /// One task sends what is said, in order, so that the session never waits for Codex.
    say: mpsc::UnboundedSender<Say>,
    tasks: [JoinHandle<()>; 2],
}

impl Drop for Codex {
    fn drop(&mut self) {
        self.tasks.iter().for_each(JoinHandle::abort);
    }
}

impl Codex {
    pub fn new(cx: &Cx, group: u32) -> Codex {
        let shared = Arc::new(Shared::default());
        let follow = tokio::spawn(follow::follow(cx.clone(), group, shared.clone()));
        let (say, mut said) = mpsc::unbounded_channel::<Say>();
        let (cx, with) = (cx.clone(), shared.clone());
        let talk = tokio::spawn(async move {
            while let Some(say) = said.recv().await {
                let settled = with.settled().await;
                let not_opened = || {
                    let why = "Codex didn't open the conversation. Look at the terminal.";
                    crate::agents::no(Why::NotNow, why)
                };
                let (got, done) = match say {
                    Say::Words { text, files, when, done } if settled => {
                        (act::say(&cx, &with, &text, &files, when).await, done)
                    }
                    Say::Held { id, done } if settled => (held::send(&cx, &with, &id).await, done),
                    Say::Words { done, .. } | Say::Held { done, .. } => (not_opened(), done),
                };
                // Whoever asked may be gone, and that is fine.
                let _ = done.send(got);
            }
        });
        Codex { shared, say, tasks: [follow, talk] }
    }

    pub fn output(&mut self, _cx: &Cx, view: &View, _at: u64, _bytes: &[u8], _marks: &[Marked]) {
        self.shown(view);
    }

    pub fn shown(&mut self, view: &View) {
        let seen = Seen {
            rows: view.text_rows(),
            app_cursor: view.app_cursor(),
            cursor_shown: view.cursor_shown(),
        };
        let mut state = self.shared.state();
        if state.seen != seen {
            state.seen = seen;
            self.shared.stirred.notify_one();
        }
    }

    pub fn say(&self, text: &str, files: &[String], when: When, done: Done) {
        let (text, files) = (text.to_owned(), files.to_vec());
        let _ = self.say.send(Say::Words { text, files, when, done });
    }

    pub async fn run(&mut self, cx: &Cx, command: &str, value: Option<&str>, done: Done) {
        // A message goes in its turn, and is never given up on half way.
        if command == "held/send" {
            let id = value.unwrap_or_default().to_owned();
            let _ = self.say.send(Say::Held { id, done });
            return;
        }
        let got = timeout(PATIENCE, act::run(cx, &self.shared, command, value)).await;
        // Whoever asked may be gone, and that is fine.
        let _ = done.send(got.unwrap_or_else(|_| {
            crate::agents::no(Why::Other, "Codex is slow to answer. Look at the terminal.")
        }));
    }

    pub async fn full_output(&mut self, _cx: &Cx, item: &str) -> Got {
        match self.shared.output(item) {
            Some(text) => Got::Text { text },
            None => crate::agents::no(Why::NothingThere, "That output isn't kept any more."),
        }
    }

    pub fn stash(&self) -> Option<Vec<u8>> {
        // The server has the whole conversation, and `kr codex` what still waits.
        None
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn knows_a_line_that_starts_codex_s_screen() {
        for line in ["codex", "codex resume --last", "/x/shims/codex", "'/a b/codex' -m o"] {
            assert!(super::starts(line), "{line}");
        }
        for line in ["codex exec hello", "codex login", "git status", "codexx", ""] {
            assert!(!super::starts(line), "{line}");
        }
    }
}
