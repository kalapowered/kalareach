// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Whether the program in front waits for an answer, and the card that a phone gets for it: the
//! question, the screen, and what to press.

use crate::hold;
use crate::hub::Cx;
use crate::hub::shell::UNRUN;
use crate::hub::stash::Carded;
use crate::hub::terminal_card::{self, Keys, Known, Offer, TerminalCard};
use crate::plugins;
use crate::shells::Shell;
use crate::system;
pub use crate::term::Asked;
use crate::term::{Seen, View, asked, read_as_line};
use std::time::Duration;
use tokio::time::Instant;

/// Output has stopped this long before what is on the screen counts as a question.
const STILL: Duration = Duration::from_millis(1200);
/// Longer where only a ":" says so: a line of a log or a script stops like that for a moment too.
const UNSURE: Duration = Duration::from_secs(5);
/// While the card is up, how soon the screen is looked at after new output.
const AGAIN: Duration = Duration::from_millis(300);

pub struct Waits {
    card: TerminalCard,
    /// Whose question the card is for, as [`Front::leader`].
    of: hold::Program,
    /// The card from before the last start, until it is known whether that question still stands.
    before: Option<String>,
    /// When to look at the screen.
    pub look: Option<Instant>,
    /// A card was up since the last command ended.
    carded: bool,
    printed: Instant,
    typed: Option<Instant>,
    /// Goes up with what was typed by another way than the card, so that a button tapped before
    /// that isn't taken after it.
    stamp: u64,
    /// The program may go on drawing while it asks, as an agent blinks its window's title: output
    /// then doesn't put off the look.
    pub restless: bool,
}

impl Default for Waits {
    fn default() -> Self {
        let (card, look, typed) = (TerminalCard::default(), None, None);
        Self {
            card,
            of: hold::Program::default(),
            before: None,
            look,
            carded: false,
            printed: Instant::now(),
            typed,
            stamp: 0,
            restless: false,
        }
    }
}

/// Who may be asking.
pub struct Front<'a> {
    pub pid: u32,
    /// What leads its process group. Others in the group may come and go while a question stands.
    pub leader: hold::Program,
    pub name: &'a str,
    pub tty: &'a str,
    /// Since when a line typed at the shell's prompt hasn't run, and the shell's words if it has
    /// refused it.
    pub unrun: Option<(Instant, Option<String>)>,
    /// An agent whose module has gone: a phone may only back out of what its screen asks, because
    /// nothing of what the module looks at is looked at here.
    pub back_only: bool,
}

impl Waits {
    /// Whether a phone has pressed Stop on the card since this was last asked.
    pub fn take_stopped(&mut self) -> bool {
        self.card.take_stopped()
    }

    /// The card, for the next main process.
    pub fn kept(&self) -> Option<Carded> {
        let Known { seen, id, typed, answered, .. } = self.card.kept()?;
        let (of, stamp, typed) = (self.of, self.stamp, typed.terminal);
        Some(Carded { id, of, seen, stamp, typed, answered })
    }

    /// If the same question is still on the screen, it goes on with its card.
    pub fn restore(&mut self, Carded { id, of, seen, stamp, typed, answered }: Carded) {
        (self.of, self.before, self.stamp) = (of, Some(id.clone()), stamp);
        let typed = Keys { terminal: typed, below: 0 };
        self.card.restore(Some(Known { seen, id, typed, answered, stands_since: 0 }));
    }

    /// Something was printed, or there is another reason to look again. `typed`: how often somebody
    /// has typed by now.
    pub fn printed(&mut self, typed: Keys) {
        self.printed = Instant::now();
        self.card.typed = typed;
        if self.card.up() || self.restless {
            // More output doesn't put it off, so that a card goes also under a spinner.
            self.look.get_or_insert(self.printed + AGAIN);
        } else {
            self.look = Some(self.printed + STILL);
        }
    }

    pub fn look_again(&mut self) {
        self.look = Some(Instant::now() + AGAIN);
    }

    /// Something was typed, at the desk or by a phone.
    pub fn typed(&mut self) {
        self.typed = Some(Instant::now());
    }

    /// Something else than a button of the card was typed.
    pub fn overtaken(&mut self) {
        self.typed();
        self.stamp += 1;
        if self.card.up() {
            self.look.get_or_insert(Instant::now() + AGAIN);
        }
    }

    pub fn up(&self) -> bool {
        self.card.up()
    }

    /// Returns when a phone has pressed a key on the card.
    pub async fn tapped(&mut self) {
        self.card.tapped().await;
    }

    pub fn turn_away(&mut self) {
        self.card.turn_away();
    }

    /// The command that may have asked has ended. True if it had asked something.
    pub fn command_over(&mut self, cx: &Cx) -> bool {
        self.card.withdraw();
        self.settle_before(cx);
        std::mem::take(&mut self.carded)
    }

    fn settle_before(&mut self, cx: &Cx) {
        let Some(before) = &self.before else { return };
        if self.card.kept().is_none_or(|known| known.id != *before) {
            cx.not_asked_again(before);
            self.before = None;
        }
    }

    /// Looks at the screen, and puts up, changes or takes away the card. `front` is None while
    /// nothing runs that could ask. `answer`: what a phone pressed goes in now.
    pub fn look(&mut self, cx: &Cx, view: &View, front: Option<Front<'_>>, answer: bool) {
        self.look_at(cx, view, front, answer);
        self.settle_before(cx);
    }

    fn look_at(&mut self, cx: &Cx, view: &View, front: Option<Front<'_>>, answer: bool) {
        self.look = None;
        if front.is_none() && !self.card.up() {
            return;
        }
        if let Some(Front { leader, .. }) = front {
            // The first program of a pipe may end while a later one asks.
            let same = leader.pid == self.of.pid
                && (leader.started == self.of.started || leader.started == 0);
            if !same {
                // Another one may ask the same in the same place, while a phone's answer to the one
                // before is on its way.
                self.card.withdraw();
                self.of = leader;
            }
        }
        let rows = view.text_rows();
        let (row, _) = view.cursor();
        let unrun = front.as_ref().and_then(|front| front.unrun.clone());
        if let Some((since, _)) = unrun
            && since.elapsed() < UNRUN
        {
            self.look = Some(since + UNRUN);
            return;
        }
        let front_asks = front.as_ref().filter(|_| unrun.is_none());
        let found = front_asks.and_then(|front| asked_on(view, front.tty));
        let found = unrun.map(|(_, why)| not_run(row.into(), why)).or(found);
        // A line above the cursor that a key was typed at, with nothing printed since, is a line
        // that somebody has answered.
        let found = found
            .filter(|asked| !asked.above || self.typed.is_none_or(|typed| self.printed > typed));
        let lost = front.as_ref().is_some_and(|front| front.back_only);
        let found = found.filter(|asked| !lost || asked.keys.iter().any(|key| key == "esc"));
        let (pid, name) = front.map_or((0, ""), |front| (front.pid, front.name));
        // Some programs rename themselves to nothing that reads as a name.
        let name = if name.is_empty() { "Terminal" } else { name };
        let plugin = plugins::for_command(name);
        let (text, offer, back_only) = match found {
            Some(asked) => {
                let now = Instant::now();
                // What gives its program a terminal of its own keeps this one raw.
                let whole = plugins::terminal_of(name).is_some() && read_as_line(&asked.text)
                    || Shell::called(name)
                        .is_some_and(|it| it.facts().answers_with_enter.include(&asked.text))
                        && !system::has_started(pid);
                let offer = Offer {
                    keys: asked.keys,
                    typed: asked.typed,
                    enter: asked.enter || whole,
                    answer,
                    stamp: self.stamp,
                    from: asked.from,
                };
                let new = !self.card.up() && !self.card.knows(&rows, &offer);
                if asked.unsure && new && now < self.printed + UNSURE {
                    self.look = Some(self.printed + UNSURE);
                    return;
                }
                // Another question gets another card, so that a phone hears of it, and only once
                // it has stood still: it must not appear under a finger.
                if self.card.moved_on(&asked.text, &rows, &offer) {
                    self.card.close();
                    self.look = Some(now + STILL);
                    return;
                }
                // The output has stopped already, which is what a card waits for.
                self.card.settled();
                // No key on a card in our own words, about the shell's line, buys anything.
                let manifest = plugin.as_ref().map(|plugin| &plugin.manifest);
                let back_only = !asked.own && (lost || terminal_card::buys(&rows, manifest));
                (Some(asked.text), Some(offer), back_only)
            }
            None => {
                // The one from before the last start has been answered since.
                self.card.restore(None);
                (None, None, false)
            }
        };
        self.card.offer = offer;
        let key = self.card.look(cx, &rows, view.app_cursor(), name, text.as_deref(), back_only);
        if let Some(key) = key {
            key.types(cx, pid, view.offset());
        }
        self.carded |= self.card.up();
    }
}

/// The card for a line that the shell hasn't run. A shell may keep a line that it refuses in its
/// editor, so no prompt comes and the card says why.
fn not_run(from: usize, why: Option<String>) -> Asked {
    let more = || "Not run yet: the shell waits for more".to_owned();
    let text = why.map_or_else(more, |why| format!("Not run: {why}"));
    let keys = vec!["enter".to_owned(), "ctrl+c".to_owned()];
    Asked { text, keys, from, own: true, ..Asked::default() }
}

/// What the screen asks for now.
pub fn asked_on(view: &View, tty: &str) -> Option<Asked> {
    let (row, column) = view.cursor();
    asked(&Seen {
        rows: &view.text_rows(),
        wraps: &view.wraps(),
        cols: view.cols(),
        cursor: (row.into(), column.into()),
        end: view.row_end(row).into(),
        cursor_shown: view.cursor_shown(),
        reads_lines: view.reads_lines(),
        modes: system::modes(tty),
    })
}
