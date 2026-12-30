// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Changes the mode, the model or the effort by the keys that a person would press, and looks at
//! the screen after each. The model and effort pickers can change one session only; `/model name`
//! would change the person's saved choice.

use super::{Screen, say, screen};
use crate::hub::Cx;
use std::time::Duration;
use tokio::time::{Instant, sleep};

const SHIFT_TAB: &[u8] = b"\x1b[Z";
const UP: &[u8] = b"\x1b[A";
const DOWN: &[u8] = b"\x1b[B";
const RIGHT: &[u8] = b"\x1b[C";
const LEFT: &[u8] = b"\x1b[D";
const ESC: &[u8] = b"\x1b";
/// How long the screen may take to show what a key did.
const DRAW: Duration = Duration::from_secs(3);

/// Looks until the screen says something, and gives that.
async fn seen<T>(screen: &Screen, look: impl Fn(&[String]) -> Option<T>) -> Option<T> {
    let end = Instant::now() + DRAW;
    loop {
        if let Some(found) = look(&screen.rows()) {
            return Some(found);
        }
        if Instant::now() > end {
            return None;
        }
        sleep(Duration::from_millis(40)).await;
    }
}

async fn press(cx: &Cx, screen: &Screen, key: &[u8]) -> Option<()> {
    screen.type_in(cx, key).await.ok()?.then_some(())?;
    // One key at a time, or Claude Code takes them for a paste.
    sleep(Duration::from_millis(30)).await;
    Some(())
}

/// Goes round the modes until the footer shows the one that is wanted. Gives the one that was on.
pub async fn mode(cx: &Cx, screen: &Screen, want: &str) -> Option<&'static str> {
    let from = seen(screen, screen::mode).await?;
    let mut now = from;
    for _ in 0..screen::MODES.len() {
        if now == want {
            return Some(from);
        }
        press(cx, screen, SHIFT_TAB).await?;
        now = seen(screen, |rows| screen::mode(rows).filter(|mode| *mode != now)).await?;
    }
    None
}

/// Opens a picker by its command.
async fn open(cx: &Cx, screen: &Screen, command: &str, (draft, idle): (bool, bool)) -> Option<()> {
    let said = say::message(cx, screen, command, &[], draft, idle, false).await.ok()?;
    matches!(said, say::Said::Sent).then_some(())
}

/// Picks the model with this name, for this session.
pub async fn model(cx: &Cx, screen: &Screen, name: &str, at: (bool, bool)) -> Option<()> {
    open(cx, screen, "/model", at).await?;
    let (names, at) = seen(screen, screen::models).await?;
    let Some(want) = names.iter().position(|row| row == name) else {
        press(cx, screen, ESC).await?;
        return None;
    };
    let key = if want > at { DOWN } else { UP };
    for _ in 0..want.abs_diff(at) {
        press(cx, screen, key).await?;
    }
    let there = seen(screen, |rows| screen::models(rows).filter(|(_, at)| *at == want)).await;
    if there.is_none() {
        press(cx, screen, ESC).await?;
        return None;
    }
    for_this_session(cx, screen).await
}

/// Takes what the picker stands on, for this session. With a conversation that has to be read
/// again for it, Claude Code asks whether it really should, and the person has said so.
async fn for_this_session(cx: &Cx, screen: &Screen) -> Option<()> {
    press(cx, screen, b"s").await?;
    let asks = seen(screen, |rows| {
        if screen::asks_to_switch(rows) {
            return Some(true);
        }
        screen::mode(rows).map(|_| false)
    })
    .await?;
    if asks {
        press(cx, screen, b"\r").await?;
        seen(screen, screen::mode).await?;
    }
    Some(())
}

/// Picks the effort, for this session.
pub async fn effort(cx: &Cx, screen: &Screen, level: &str, at: (bool, bool)) -> Option<()> {
    let want = screen::EFFORTS.iter().position(|one| *one == level)?;
    open(cx, screen, "/effort", at).await?;
    let at = seen(screen, screen::effort).await?;
    let key = if want > at { RIGHT } else { LEFT };
    for _ in 0..want.abs_diff(at) {
        press(cx, screen, key).await?;
    }
    let there = seen(screen, |rows| screen::effort(rows).filter(|at| *at == want)).await;
    if there.is_none() {
        press(cx, screen, ESC).await?;
        return None;
    }
    for_this_session(cx, screen).await
}
