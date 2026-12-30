// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Whether the program in front waits for an answer, and the card that a phone gets for it: the
//! question, the screen, and what to press.

use crate::agents::UNRUN;
use crate::agents::codex::menus;
use crate::agents::opencode::screen as opencode;
use crate::agents::terminal_card::{Offer, TerminalCard};
use crate::hub::Cx;
use crate::plugins;
use crate::shells::Shell;
use crate::system;
pub use crate::term::Asked;
use crate::term::{Seen, View, asked, cmd_reads_line, read_as_line};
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
    /// When to look at the screen.
    pub look: Option<Instant>,
    /// A card was up since the last command ended.
    carded: bool,
    printed: Instant,
    typed: Option<Instant>,
    /// Goes up with what was typed by another way than the card, so that a button tapped before
    /// that isn't taken after it.
    stamp: u64,
    /// The program may go on drawing while it asks, as Codex blinks its window's title: output
    /// then doesn't put off the look.
    pub restless: bool,
}

impl Default for Waits {
    fn default() -> Self {
        let (card, look, typed) = (TerminalCard::default(), None, None);
        Self {
            card,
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
    pub name: &'a str,
    pub tty: &'a str,
    /// A Codex that nothing of ours follows: only its menus are cards, as its screen holds lines
    /// that read like questions while it asks nothing.
    pub codex: bool,
    /// The same of OpenCode: only its dialogs are cards.
    pub opencode: bool,
    /// Since when a line typed at the shell's prompt hasn't run, and the shell's words if it has
    /// refused it.
    pub unrun: Option<(Instant, Option<String>)>,
}

impl Waits {
    /// Something was printed, or there is another reason to look again.
    /// Whether a phone has pressed Stop on the card since this was last asked.
    pub fn take_stopped(&mut self) -> bool {
        self.card.take_stopped()
    }

    pub fn printed(&mut self) {
        self.printed = Instant::now();
        if self.card.up() || self.restless {
            // More output doesn't put it off, so that a card goes also under a spinner.
            self.look.get_or_insert(self.printed + AGAIN);
        } else {
            self.look = Some(self.printed + STILL);
        }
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
    pub fn command_over(&mut self) -> bool {
        self.card.withdraw();
        std::mem::take(&mut self.carded)
    }

    /// Looks at the screen, and puts up, changes or takes away the card. `front` is None while
    /// nothing runs that could ask. `answer`: what a phone pressed goes in now.
    pub fn look(&mut self, cx: &Cx, view: &View, front: Option<Front<'_>>, answer: bool) {
        self.look = None;
        if front.is_none() && !self.card.up() {
            return;
        }
        let rows = view.text_rows();
        if let Some(front) = front.as_ref().filter(|front| front.codex) {
            self.card.offer = None;
            let waits = menus::asks(&rows, view.cursor_shown());
            menus::show(&mut self.card, cx, &rows, (view.app_cursor(), front.pid), waits);
            self.carded |= self.card.up();
            if self.card.coming() {
                self.look = Some(Instant::now() + AGAIN);
            }
            return;
        }
        self.card.menu = None;
        if let Some(front) = front.as_ref().filter(|front| front.opencode) {
            self.card.offer = None;
            self.card.confirms = None;
            let dialog = opencode::dialog(&rows, view.cursor_shown());
            let waits = dialog.is_some().then_some("");
            let shown = dialog.unwrap_or_default();
            // Which choice is taken shows in colour alone, which a card has none of: from there
            // the dialog can only be dismissed.
            self.card.look(cx, &shown, (view.app_cursor(), front.pid), "OpenCode", waits, true);
            self.carded |= self.card.up();
            if self.card.coming() {
                self.look = Some(Instant::now() + AGAIN);
            }
            return;
        }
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
        let (pid, name) = front.map_or((0, ""), |front| (front.pid, front.name));
        // Some programs rename themselves to nothing that reads as a name.
        let name = if name.is_empty() { "Terminal" } else { name };
        let (text, offer) = match found {
            Some(asked) => {
                let now = Instant::now();
                if asked.unsure && !self.card.up() && now < self.printed + UNSURE {
                    self.look = Some(self.printed + UNSURE);
                    return;
                }
                // What gives its program a terminal of its own keeps this one raw.
                let whole = plugins::terminal_of(name).is_some() && read_as_line(&asked.text)
                    || Shell::called(name).is_some_and(|it| it.facts().answers_with_enter)
                        && cmd_reads_line(&asked.text)
                        && !system::has_started(pid);
                let offer = Offer {
                    keys: asked.keys,
                    typed: asked.typed,
                    enter: asked.enter || whole,
                    answer,
                    stamp: self.stamp,
                    from: asked.from,
                    own: asked.own,
                };
                // Another question gets another card, so that a phone hears of it, and only once
                // it has stood still: it must not appear under a finger.
                if self.card.moved_on(&asked.text, &rows, &offer) {
                    self.card.close();
                    self.look = Some(now + STILL);
                    return;
                }
                // The output has stopped already, which is what a card waits for.
                self.card.settled();
                (Some(asked.text), Some(offer))
            }
            None => (None, None),
        };
        self.card.offer = offer;
        self.card.look(cx, &rows, (view.app_cursor(), pid), name, text.as_deref(), false);
        self.carded |= self.card.up();
    }
}

/// The card for a line that the shell hasn't run. fish keeps a line that it refuses in its editor,
/// so no prompt comes and the card says why.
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
