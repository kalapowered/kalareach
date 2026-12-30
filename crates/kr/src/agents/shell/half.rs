// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Stop while a line from the phone is on its way into the shell. The shell may have read a part of
//! it, the rest is thrown away, and a shell that is between a command and its prompt can miss the
//! Ctrl-C. The part would then stand at the prompt, and whatever is typed next would run with it.
//! So Ctrl-C goes in again until the shell has taken it, and the phone's next line waits for that.

use super::Shell;
use super::typing::{TYPED, Typing, give_back};
use crate::agents;
use crate::hub::Cx;
use kr_wire::Why;
use std::time::Duration;
use tokio::time::Instant;

/// How long a line that was typed at the prompt may still be on its way in.
const GOES_IN: Duration = Duration::from_secs(1);
/// How long a shell that has begun to draw its prompt takes until it reads there.
const DRAWS: Duration = Duration::from_millis(300);
/// How long it has to draw a new prompt for a Ctrl-C.
const ANSWERS: Duration = Duration::from_millis(500);
/// fish draws none when nothing stands there.
const TIMES: u8 = 3;

pub(super) struct Half {
    /// When Ctrl-C goes in again, or when the prompt is clean if it was pressed often enough.
    at: Instant,
    pressed: u8,
    /// What the person has sent since.
    behind: Vec<(Cx, Typing)>,
}

impl Shell {
    /// Somebody else types now. `stops`: that is Ctrl-C, from a phone.
    pub(super) fn half_way(&mut self, stops: bool) {
        let typed = self.unrun.as_ref().is_some_and(|line| line.since.elapsed() < GOES_IN);
        let half = self.half.is_some() || typed || self.waiting.goes_to_shell();
        self.not_behind(TYPED);
        if stops && half && self.marked {
            let at = Instant::now() + ANSWERS;
            self.half = Some(Half { at, pressed: 0, behind: Vec::new() });
        }
    }

    /// Ctrl-C is not for what runs or is typed now, nor is what waits behind it.
    pub(super) fn not_behind(&mut self, why: &'static str) {
        for (cx, line) in self.half.take().into_iter().flat_map(|half| half.behind) {
            give_back(&cx, line, agents::no(Why::NotNow, why));
        }
    }

    /// The shell draws a prompt: for our Ctrl-C, or because a command ended.
    pub(super) fn half_way_prompt(&mut self) {
        if let Some(half) = &mut self.half {
            half.at = Instant::now() + DRAWS;
            half.pressed = if half.pressed == 0 { 0 } else { TIMES };
        }
    }

    pub(super) fn clears_at(&self) -> Option<Instant> {
        self.half.as_ref().map(|half| half.at)
    }

    /// Keeps a line until the prompt is clean. Gives it back if it is.
    pub(super) fn after_half(&mut self, cx: &Cx, line: Typing) -> Option<Typing> {
        let Some(half) = &mut self.half else { return Some(line) };
        half.behind.push((cx.clone(), line));
        None
    }

    /// Clears the prompt when it is time to, and types what waited for that.
    pub(super) async fn clear_half(&mut self, cx: &Cx) {
        let Some(half) = self.half.as_mut().filter(|half| half.at <= Instant::now()) else {
            return;
        };
        if half.pressed < TIMES {
            (half.at, half.pressed) = (Instant::now() + ANSWERS, half.pressed + 1);
            let _ = cx.type_in(b"\x03").await;
            return;
        }
        for (cx, line) in self.half.take().into_iter().flat_map(|half| half.behind) {
            self.type_at_prompt(&cx, line).await;
        }
    }
}
