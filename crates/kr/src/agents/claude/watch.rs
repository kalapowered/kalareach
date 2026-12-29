// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What the follower looks at now and then: the screen, the ports and whether Claude Code is
//! still there.

use super::follow::{Follow, Msg};
use super::{links, screen, trust};
use crate::hub::AskTicket;
use crate::system;
use kr_wire::{AskWhat, What};
use std::time::Duration;
use tokio::sync::oneshot;

/// How long without a single hook before Conversation says that it can't follow.
const SILENT: Duration = Duration::from_secs(20);

/// A dialog that no hook reports, while it is on the screen.
pub struct Shown {
    text: &'static str,
    ask: Waiting,
}

enum Waiting {
    /// Only the terminal can answer it.
    Terminal(AskTicket),
    /// A phone can answer it too.
    Phone(oneshot::Sender<()>),
}

impl Shown {
    /// It is off the screen, and `how` says why.
    fn over(self, how: &str) {
        match self.ask {
            Waiting::Terminal(ticket) => ticket.answered_here(how),
            Waiting::Phone(settle) => {
                // Its task has ended if a phone answered it.
                let _ = settle.send(());
            }
        }
    }
}

impl Follow {
    /// Returns false once Claude Code is gone.
    pub(super) fn watch(&mut self) -> bool {
        if !system::alive(self.program.pid) {
            self.left_behind();
            self.close_asks();
            self.drop_waiting();
            // What it started goes with it.
            for (id, what) in self.links.found(&Default::default()) {
                self.cx.put(id, what);
            }
            if let Some(shown) = self.dialog.take() {
                shown.over("Claude Code was closed");
            }
            return false;
        }
        let rows = self.screen.rows();
        self.watch_dialog(&rows);
        self.watch_shown();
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
        let connected = self.connected.is_some();
        let found = screen::dialog(rows).filter(|dialog| dialog.later || !connected);
        match (found, &self.dialog) {
            (Some(dialog), shown) if shown.as_ref().is_none_or(|old| old.text != dialog.text) => {
                if let Some(old) = self.dialog.take() {
                    old.over("Answered in Terminal");
                }
                let id: String =
                    system::random::<16>().iter().map(|b| format!("{b:02x}")).collect();
                let ask = if dialog.trust {
                    Waiting::Phone(trust::ask(&self.cx, &self.screen, self.program.pid, id))
                } else {
                    let what = AskWhat::InTerminal { text: dialog.text.to_owned() };
                    Waiting::Terminal(self.cx.ask(id, "Claude Code", what))
                };
                self.dialog = Some(Shown { text: dialog.text, ask });
            }
            (None, Some(_)) => {
                if let Some(shown) = self.dialog.take() {
                    shown.over("Answered in Terminal");
                }
            }
            (None, None) if !connected && !self.silent && self.born.elapsed() > SILENT => {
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
        // A conversation in the background runs what it starts below its own process.
        let other = self.moved.viewer.and(self.owner);
        tokio::task::spawn_blocking(move || {
            let mut ports = links::listening(pid);
            if let Some(other) = other {
                ports.extend(links::listening(other));
            }
            if let Some(me) = me.upgrade() {
                let _ = me.send(what(ports));
            }
        });
    }
}
