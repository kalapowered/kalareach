// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The text on the screen as a phone shows it, sent at most ten times a second.

use crate::hub::Cx;
use crate::term::View;
use kr_wire::{ScreenText, Spot};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::time::{Instant, sleep_until};

const EVERY: Duration = Duration::from_millis(100);

/// The screen as it is, without empty rows at the end.
pub fn of(view: &View) -> ScreenText {
    let (row, col) = view.cursor();
    let cursor = view.cursor_shown().then(|| Spot { row: row.into(), col: col.into() });
    let mut rows = view.rows();
    let used = (0..rows.len()).rev().find(|&row| view.row_end(row as u16) > 0).unwrap_or(0);
    rows.truncate(used.max(usize::from(row)) + 1);
    let wraps = goes_on(view, rows.len());
    ScreenText { title: String::new(), rows, cursor, status: String::new(), wraps }
}

/// A pager talks on its last line. That goes under the page, and the page, which has no cursor to
/// pull the view down, shows from its top.
pub fn paged(view: &View) -> ScreenText {
    let mut screen = of(view);
    screen.cursor = None;
    let row = usize::from(view.cursor().0);
    if row + 1 == screen.rows.len() {
        screen.rows.pop();
        screen.wraps = goes_on(view, screen.rows.len());
        let line = view.text_rows().swap_remove(row);
        // A lone colon only says that less waits.
        if line.trim() != ":" {
            screen.status = line.trim().to_owned();
        }
    }
    screen
}

/// The rows among the first `shown` whose line goes on in another of them.
fn goes_on(view: &View, shown: usize) -> Vec<u32> {
    view.wraps().into_iter().filter(|&row| (row as usize) + 1 < shown).collect()
}

/// Sends screens, and always the last one. Once it is dropped, nothing more goes out.
#[derive(Default)]
pub struct Sender {
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    next: Option<ScreenText>,
    sent: Option<Instant>,
    waiting: bool,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Sender {
    pub fn send(&self, cx: &Cx, screen: ScreenText) {
        let mut state = lock(&self.state);
        let now = Instant::now();
        let due = state.sent.map_or(now, |sent| sent + EVERY);
        if !state.waiting && due <= now {
            state.sent = Some(now);
            cx.screen(screen);
            return;
        }
        state.next = Some(screen);
        if !std::mem::replace(&mut state.waiting, true) {
            let (shared, cx) = (self.state.clone(), cx.clone());
            tokio::spawn(async move {
                sleep_until(due).await;
                let mut state = lock(&shared);
                state.waiting = false;
                if let Some(screen) = state.next.take() {
                    state.sent = Some(Instant::now());
                    cx.screen(screen);
                }
            });
        }
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        lock(&self.state).next = None;
    }
}
