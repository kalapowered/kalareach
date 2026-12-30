// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What the follower looks at now and then: the screen, the ports and whether Claude Code is
//! still there.

use super::follow::{Follow, Msg};
use super::held::By;
use super::{first_start, links, screen, yes_no};
use crate::hub::now;
use crate::system;
use kr_wire::{SessionState, What};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

/// How long without a single hook before Conversation says that it can't follow.
const SILENT: Duration = Duration::from_secs(20);
/// A Claude Code that hasn't asked for pastes after this long shows something else than its own
/// screens, and that may wait for a key too.
const SLOW: Duration = Duration::from_secs(5);
/// How long it has to be written down as idle, or as busy: the word changes a moment after a hook.
const AT_REST: Duration = Duration::from_secs(3);
const AT_WORK: Duration = Duration::from_secs(1);

impl Follow {
    /// Returns false once Claude Code is gone.
    pub(super) fn watch(&mut self) -> bool {
        if !system::alive(self.program.pid) {
            self.left_behind();
            self.close_asks();
            self.drop_waiting("Claude Code was closed before it took this.");
            self.hold_unsent();
            if !(self.moved.viewer.is_some() && self.owner.is_some_and(system::alive)) {
                self.hold_waiting();
                for entry in self.reading.stop_background(now()) {
                    self.cx.put(entry.id, entry.what);
                }
            }
            // What it started goes with it.
            for (id, what) in self.links.found(&Default::default()) {
                self.cx.put(id, what);
            }
            self.card.withdraw();
            self.yes_no = None;
            self.watch_sign_in(&[]);
            return false;
        }
        let rows = self.screen.rows();
        self.watch_dialog(&rows);
        self.watch_sign_in(&rows);
        self.watch_summary(&rows);
        self.watch_shown();
        self.watch_work();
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

    /// A phone can answer what is asked with a yes and a no. The question about a new folder comes
    /// before Claude Code starts.
    fn watch_dialog(&mut self, rows: &[String]) {
        let known = screen::dialog(rows);
        // Setting up, signing in and what else waits for a key come before the first hook. A phone
        // gets those, so it isn't for Conversation to say that it can't follow: also on a screen
        // under the greeting that isn't one we know.
        let waits = self.card.up() || self.card.coming();
        if known.is_some() || waits || first_start::greets(rows) && !screen::input(rows) {
            self.quiet_since = Instant::now();
        }
        let asks = known.and_then(|dialog| dialog.asks);
        let asks = asks.filter(|asks| **asks != screen::TRUST || self.connected.is_none());
        // Where another one follows at once, the first is over, and the next look finds the other.
        let asks = asks.filter(|asks| self.yes_no.as_ref().is_none_or(|(open, _)| open == asks));
        match (asks, self.yes_no.take()) {
            (Some(asks), None) => {
                // Under the id that a main process before this one asked the same under, if it did.
                let known = self.yes_no_id.take().filter(|(yes, _)| yes == asks.yes);
                let id = known.map_or_else(
                    || system::random::<16>().iter().map(|b| format!("{b:02x}")).collect(),
                    |(_, id)| id,
                );
                self.yes_no_id = Some((asks.yes.to_owned(), id.clone()));
                let settle = yes_no::ask(&self.cx, &self.screen, self.program.pid, asks, id);
                self.yes_no = Some((asks, settle));
            }
            (Some(_), shown) => self.yes_no = shown,
            // Its task has ended if a phone answered it.
            (None, Some((_, settle))) => {
                self.yes_no_id = None;
                let _ = settle.send(());
            }
            (None, None) => {
                // One that was answered while kr was away won't be asked again.
                if self.connected.is_some() {
                    self.yes_no_id = None;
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

    /// A hook can get lost, one that fires while the main process is away for one, and a long reply
    /// or a turn that follows an Esc at the desk has none. What Claude Code says below its prompt
    /// and writes down about itself then tells that it works, or that it has stopped.
    fn watch_work(&mut self) {
        // Only the last main process knew that turn, and it may have ended since.
        let left = self.working.is_none()
            && self
                .cx
                .info()
                .is_some_and(|info| matches!(info.state, SessionState::Working { .. }));
        let asks = !self.asks.is_empty();
        // After its answer only hooks run.
        let begins = !asks
            && self.working.is_none()
            && !self.reading.answered
            && !self.is_away()
            && self.runs();
        let rests = self.status() == Some(false);
        let ends = !asks && (rests && self.working.is_some() || left && (rests || !self.runs()));
        if !begins && !ends {
            self.differs_since = None;
            return;
        }
        let since = *self.differs_since.get_or_insert_with(Instant::now);
        if since.elapsed() <= if begins { AT_WORK } else { AT_REST } {
            return;
        }
        self.differs_since = None;
        if begins && self.halted && self.reading.news {
            // It waited in the queue when the person stopped the turn, or began while the main
            // process was away, so no hook told of it.
            self.stop(By::Itself, oneshot::channel().0);
        } else if begins {
            self.work();
        } else {
            let done = (rests || self.reading.answered) && !self.stopped;
            self.turn_over(match done {
                true => SessionState::Finished { at: now(), failed: false },
                false => SessionState::Idle,
            });
        }
    }

    /// Puts whatever waits for a key on the phone, if no hook and no ask of ours says what it is.
    pub(super) fn look_for_dialog(&mut self) {
        self.look_for_reasons();
        // While we type, for a message or a picker, what is on the screen is our doing.
        let Ok(_free) = self.keyboard.try_lock() else { return };
        if !self.asks.is_empty() || self.asks_yes_no() {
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
