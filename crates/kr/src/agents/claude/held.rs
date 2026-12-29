// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Messages that waited when the person stopped Claude Code. Esc alone would run them at once, so
//! Stop first takes them back into the box, as Up does at the desk, and clears it. Nothing sends
//! them then until the person says so.

use super::follow::{Follow, Msg};
use super::{Screen, say, screen};
use crate::agents::no;
use crate::hold;
use crate::hub::{Cx, Done};
use kr_wire::{Got, What, When, Why};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, oneshot};
use tokio::time::sleep;

const UP: &[u8] = b"\x1b[A";
const ESC: &[u8] = b"\x1b";
/// Puts a half-typed line aside, and brings it back.
const STASH: &[u8] = b"\x13";
const CLEAR: &[u8] = b"\x03";

/// Takes what waits into the box, stops Claude Code and clears the box. A line that somebody left
/// half typed at the desk stays.
async fn take_back(cx: &Cx, screen: &Screen, draft: bool) -> Result<bool, hold::Closed> {
    let typed = |rows: &[String]| screen::prompt(rows).is_some_and(|held| held != "❯");
    if draft {
        if !screen.type_in(cx, STASH).await? {
            return Ok(false);
        }
        sleep(Duration::from_millis(80)).await;
    }
    if !screen.type_in(cx, UP).await? {
        return Ok(false);
    }
    // Until the box holds them, and no longer says how to get them there.
    let back = |rows: &[String]| {
        typed(rows) && !screen::prompt(rows).is_some_and(|held| held.contains("uptoeditqueued"))
    };
    say::until(screen, say::DRAW, back).await;
    if !screen.type_in(cx, ESC).await? {
        return Ok(false);
    }
    sleep(Duration::from_millis(500)).await;
    // Only with words in the box: on an empty one this key is the first of two that quit.
    if typed(&screen.rows()) && !screen.type_in(cx, CLEAR).await? {
        return Ok(false);
    }
    if draft {
        sleep(Duration::from_millis(200)).await;
        screen.type_in(cx, STASH).await?;
    }
    Ok(true)
}

async fn press_stop(
    cx: &Cx,
    screen: &Screen,
    keyboard: &Mutex<()>,
    waits: bool,
    draft: bool,
) -> Result<bool, hold::Closed> {
    if waits {
        let _turn = keyboard.lock().await;
        take_back(cx, screen, draft).await
    } else {
        screen.type_in(cx, ESC).await
    }
}

impl Follow {
    /// The stop button.
    pub(super) fn stop(&mut self, done: Done) {
        self.follow();
        // Where a dialog takes the keys, Up moves in it.
        let waits = self.reading.waits() && screen::input(&self.screen.rows());
        let draft = self.draft();
        let (cx, screen) = (self.cx.clone(), self.screen.clone());
        let keyboard = Arc::clone(&self.keyboard);
        tokio::spawn(async move {
            let got = match press_stop(&cx, &screen, &keyboard, waits, draft).await {
                Ok(true) => Got::Done,
                Ok(false) => no(Why::Gone, "Claude Code isn't in front now."),
                Err(hold::Closed) => no(Why::Gone, "This session has ended."),
            };
            let _ = done.send(got);
        });
    }

    /// "Send" on a held message: Claude Code takes it at once, or queues it if it works again.
    pub(super) fn send_held(&mut self, id: &str, done: Done) {
        if let Some(why) = self.held() {
            let _ = done.send(no(Why::NotNow, why));
            return;
        }
        let Some(text) = self.reading.release(id) else {
            let _ = done.send(no(Why::NothingThere, "That message isn't waiting any more."));
            return;
        };
        let files = self.sent_files.iter().rev().find(|(sent, _)| *sent == text);
        let files = files.map(|(_, files)| files.clone()).unwrap_or_default();
        let queued = self.working.is_some();
        let what = What::Said { text: text.clone(), files: Vec::new(), queued, held: false };
        self.cx.put(id, what);
        let (told, sent) = oneshot::channel();
        self.type_message(text.clone(), files, When::Queue, Some(told));
        let (me, id) = (self.me.clone(), id.to_owned());
        tokio::spawn(async move {
            let got = sent.await.unwrap_or_else(|_| no(Why::Gone, "This session has ended."));
            if got != Got::Done
                && let Some(me) = me.upgrade()
            {
                let _ = me.send(Msg::Unsent { id, text });
            }
            let _ = done.send(got);
        });
    }

    /// "Delete" on a held message.
    pub(super) fn delete_held(&mut self, id: &str, done: Done) {
        if self.reading.delete(id) {
            let text = "A queued message was deleted.".to_owned();
            self.cx.put(id, What::Note { text, bad: false });
        }
        let _ = done.send(Got::Done);
    }
}
