// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What the follower looks at now and then: the screen, the ports and whether Claude Code is
//! still there.

use super::follow::{Follow, Msg};
use super::{first_start, links, screen, sessions, trust};
use crate::hub::now;
use crate::system;
use kr_wire::{SessionState, What};
use std::time::{Duration, Instant};

/// How long without a single hook before Conversation says that it can't follow.
const SILENT: Duration = Duration::from_secs(20);
/// A Claude Code that hasn't asked for pastes after this long shows something else than its own
/// screens, and that may wait for a key too.
const SLOW: Duration = Duration::from_secs(5);
/// How long it has to be written down as idle: the word changes a moment after a prompt's hook.
const AT_REST: Duration = Duration::from_secs(3);

impl Follow {
    /// Returns false once Claude Code is gone.
    pub(super) fn watch(&mut self) -> bool {
        if !system::alive(self.program.pid) {
            self.left_behind();
            self.close_asks();
            self.drop_waiting();
            self.hold_unsent();
            if !(self.moved.viewer.is_some() && self.owner.is_some_and(system::alive)) {
                for entry in self.reading.stop_background(now()) {
                    self.cx.put(entry.id, entry.what);
                }
            }
            // What it started goes with it.
            for (id, what) in self.links.found(&Default::default()) {
                self.cx.put(id, what);
            }
            self.card.withdraw();
            self.trust = None;
            self.watch_sign_in(&[]);
            return false;
        }
        let rows = self.screen.rows();
        self.watch_dialog(&rows);
        self.watch_sign_in(&rows);
        self.watch_summary(&rows);
        self.watch_shown();
        self.watch_rest();
        // While a picker goes round the modes, the footer shows those on the way.
        if self.keyboard.try_lock().is_ok()
            && let Some(mode) = screen::mode(&rows)
            && self.set_mode(mode)
        {
            self.palette();
        }
        if self.links.due() {
            self.look_at_ports(Msg::Ports);
        }
        true
    }

    /// The question about a new folder comes before Claude Code starts, and a phone can answer it.
    fn watch_dialog(&mut self, rows: &[String]) {
        let known = screen::dialog(rows);
        // Setting up, signing in and what else waits for a key come before the first hook. A phone
        // gets those, so it isn't for Conversation to say that it can't follow: also on a screen
        // under the greeting that isn't one we know.
        let waits = self.card.up() || self.card.coming();
        if known.is_some() || waits || first_start::greets(rows) && !screen::input(rows) {
            self.quiet_since = Instant::now();
        }
        let asks = self.connected.is_none() && known.is_some_and(|dialog| dialog.trust);
        match (asks, self.trust.take()) {
            (true, None) => {
                // Under the id that a main process before this one asked it under, if it did.
                let id = self.trust_id.take().unwrap_or_else(|| {
                    system::random::<16>().iter().map(|b| format!("{b:02x}")).collect()
                });
                self.trust_id = Some(id.clone());
                let settle = trust::ask(&self.cx, &self.screen, self.program.pid, id);
                self.trust = Some(settle);
            }
            (true, shown) => self.trust = shown,
            // Its task has ended if a phone answered it.
            (false, Some(settle)) => {
                self.trust_id = None;
                let _ = settle.send(());
            }
            (false, None) => {
                // One that was answered while kr was away won't be asked again.
                if self.connected.is_some() {
                    self.trust_id = None;
                }
                if self.connected.is_none() && !self.silent && self.quiet_since.elapsed() > SILENT {
                    self.silent = true;
                    let text = "Conversation can't follow this Claude Code. It works in Terminal.";
                    let note = What::Note { text: text.to_owned(), bad: true };
                    self.cx.put("claude:connected", note);
                }
            }
        }
    }

    /// Summarising a conversation at rest takes a while, and only the screen says that it goes on.
    fn watch_summary(&mut self, rows: &[String]) {
        if screen::summarising(rows) {
            if self.working.is_none() {
                self.summarising = true;
                self.work();
                self.cx.line("Summarising the conversation");
            }
        } else if std::mem::take(&mut self.summarising) {
            self.turn_over(SessionState::Idle);
        }
    }

    /// A hook can get lost, one that fires while the main process is away for one. What Claude Code
    /// writes down about itself then says that it has stopped.
    fn watch_rest(&mut self) {
        let working = self.cx.info().is_some_and(|info| {
            matches!(info.state, SessionState::Working { .. }) && self.asks.is_empty()
        });
        let written = self.owner.and_then(|pid| sessions::of(&self.moved.config, pid));
        if !working || written.and_then(|written| written.status).as_deref() != Some("idle") {
            self.resting_since = None;
        } else if self.resting_since.get_or_insert_with(Instant::now).elapsed() > AT_REST {
            self.resting_since = None;
            let done = SessionState::Finished { at: now(), failed: false };
            self.turn_over(if self.stopped { SessionState::Idle } else { done });
        }
    }

    /// Puts whatever waits for a key on the phone, if no hook and no ask of ours says what it is.
    pub(super) fn look_for_dialog(&mut self) {
        self.look_for_reasons();
        // While we type, for a message or a picker, what is on the screen is our doing.
        let Ok(_free) = self.keyboard.try_lock() else { return };
        let trusting = self.trust.as_ref().is_some_and(|open| !open.is_closed());
        if !self.asks.is_empty() || trusting {
            self.card.withdraw();
            return;
        }
        let rows = self.screen.rows();
        let waits = self.waits(&rows);
        let keys = (self.screen.app_cursor(), self.program.pid);
        let shown = screen::below_the_rule(screen::panel(&rows).unwrap_or(&rows));
        let shown = first_start::card(shown);
        // Before the first conversation, all that is asked stands below the greeting, also where
        // the shell's rows are still above it.
        let first = self.connected.is_none() && first_start::greets(&rows);
        let cut = !(first || screen::top_in_view(&rows));
        self.card.look(&self.cx, &shown, keys, "Claude Code", waits, cut);
    }

    /// What to call it, if something on the screen waits for a key.
    fn waits(&self, rows: &[String]) -> Option<&'static str> {
        // Only what the person would see: a suspended one has left the terminal to the shell.
        let app = self.cx.info().and_then(|info| info.app);
        let started = self.screen.paste() || self.born.elapsed() > SLOW;
        if app.as_deref() != Some("claude")
            || !started
            || screen::input(rows)
            || screen::leaving(rows)
            // For a sign-in code Conversation has the page's link, a field and a button that goes
            // back. A card would add keys that do nothing there.
            || screen::asks_code(rows) && self.screen.link().is_some()
        {
            None
        } else if screen::list(rows) {
            Some("Claude Code shows its list of conversations.")
        } else {
            Some(screen::dialog(rows).map_or("", |dialog| dialog.text))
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
