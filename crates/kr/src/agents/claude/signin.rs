// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Signing in. Claude Code prints the address of a page and takes the code that the page shows.
//! No hook says so: only the screen does.

use super::follow::Follow;
use super::{palette, say, screen};
use crate::agents::no;
use crate::hub::{Done, now};
use kr_wire::{SessionState, What, Why};
use std::sync::Arc;

impl Follow {
    /// The address is long and wraps on the screen, so Conversation has it as a link. While the
    /// code is asked there is a button too: a phone takes what a person types only for a program
    /// that has buttons.
    pub(super) fn watch_sign_in(&mut self, rows: &[String]) {
        let link = screen::asks_code(rows).then(|| self.screen.link().unwrap_or_default());
        if link == self.sign_in {
            return;
        }
        let changed = link.is_some() != self.sign_in.is_some();
        // Each sign-in has its own item, so that the link stands where the person is reading.
        let item = |url: &str| format!("claude:sign-in:{url}");
        if let Some(old) = self.sign_in.as_deref().filter(|url| !url.is_empty()) {
            // Its address is of no use any more.
            let text = "Claude Code asked you to sign in.".to_owned();
            self.cx.put(item(old), What::Note { text, bad: false });
        }
        if let Some(url) = link.as_deref().filter(|url| !url.is_empty()) {
            let text = format!("To sign in, [open this page]({url}). Then send the code here.");
            self.cx.put(item(url), What::Wrote { text, writing: false });
        }
        self.sign_in = link;
        if changed {
            // There is no card for this, and without a word the list of sessions says "Ready".
            let asks = self.sign_in.is_some();
            self.cx.state(match asks {
                true => SessionState::NeedsYou { since: now() },
                false => SessionState::Idle,
            });
            self.cx.line(if asks { "Waits for the code to sign in" } else { "" });
        }
        if changed && self.connected.is_some() {
            self.palette();
        } else if changed {
            let back = self.sign_in.is_some().then(palette::button_back);
            self.cx.commands(back.into_iter().collect());
        }
    }

    /// The code goes into the field that asks for it and nowhere else: Conversation keeps nothing
    /// of it.
    pub(super) fn send_code(&mut self, text: &str, files: &[String], done: Done) {
        let code = text.trim().to_owned();
        if !files.is_empty() || code.len() < 20 || !code.chars().all(|c| c.is_ascii_graphic()) {
            let text = "Claude Code didn't take that code. Copy the whole code from the page and send \
                        it again, or tap Cancel sign-in to get a new link.";
            let _ = done.send(no(Why::NotNow, text));
            return;
        }
        let (cx, screen) = (self.cx.clone(), self.screen.clone());
        let keyboard = Arc::clone(&self.keyboard);
        tokio::spawn(async move {
            let _turn = keyboard.lock().await;
            let _ = done.send(say::code(&cx, &screen, &code).await);
        });
    }
}
