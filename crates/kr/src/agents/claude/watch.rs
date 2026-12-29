// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What the follower looks at now and then: the screen, the ports and whether Claude Code is
//! still there.

use super::follow::{Follow, Msg};
use super::{links, screen};
use crate::hub::AskTicket;
use crate::system;
use kr_wire::{AskWhat, What};
use std::time::Duration;

/// How long without a single hook before Conversation says that it can't follow.
const SILENT: Duration = Duration::from_secs(20);

/// A dialog that only the terminal can answer, while it is on the screen.
pub struct Shown {
    text: &'static str,
    ticket: AskTicket,
}

impl Follow {
    /// Returns false once Claude Code is gone.
    pub(super) fn watch(&mut self) -> bool {
        if !system::alive(self.program.pid) {
            self.close_asks();
            // What it started goes with it.
            for (id, what) in self.links.found(&Default::default()) {
                self.cx.put(id, what);
            }
            if let Some(shown) = self.dialog.take() {
                shown.ticket.answered_here("Claude Code was closed");
            }
            return false;
        }
        let rows = self.screen.rows();
        self.watch_dialog(&rows);
        if let Some(mode) = screen::mode(&rows)
            && mode != self.mode
        {
            mode.clone_into(&mut self.mode);
            self.bypass |= mode == "bypassPermissions";
            self.palette();
        }
        if self.links.due() {
            self.look_at_ports(Msg::Ports);
        }
        true
    }

    fn watch_dialog(&mut self, rows: &[String]) {
        let found = screen::dialog(rows).filter(|dialog| dialog.later || !self.connected);
        match (found, &self.dialog) {
            (Some(dialog), shown) if shown.as_ref().is_none_or(|old| old.text != dialog.text) => {
                let id: String =
                    system::random::<16>().iter().map(|b| format!("{b:02x}")).collect();
                let what = AskWhat::InTerminal { text: dialog.text.to_owned() };
                let ticket = self.cx.ask(id, "Claude Code", what);
                self.dialog = Some(Shown { text: dialog.text, ticket });
            }
            (None, Some(_)) => {
                if let Some(shown) = self.dialog.take() {
                    shown.ticket.answered_here("Answered in Terminal");
                }
            }
            (None, None) if !self.connected && !self.silent && self.born.elapsed() > SILENT => {
                self.silent = true;
                let text = "Conversation can't follow this Claude Code. It works in Terminal.";
                self.cx.put("claude:connected", What::Note { text: text.to_owned(), bad: true });
            }
            _ => {}
        }
    }

    /// Lists the ports away from this task, and sends them back as `what` says.
    pub(super) fn look_at_ports(&self, what: fn(std::collections::BTreeSet<u16>) -> Msg) {
        let (me, pid) = (self.me.clone(), self.program.pid);
        tokio::task::spawn_blocking(move || {
            let ports = links::listening(pid);
            if let Some(me) = me.upgrade() {
                let _ = me.send(what(ports));
            }
        });
    }
}
