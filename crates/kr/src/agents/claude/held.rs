// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Messages that waited when the person stopped Claude Code. Esc alone would run them at once, so
//! Stop first takes them back into the box, as Up does at the desk, and clears it. Nothing sends
//! them then until the person says so. What it takes to send one is kept with its row.

use super::follow::{Follow, Msg, Waiting};
use super::transcript::Typed;
use super::{Screen, say, screen};
use crate::agents::no;
use crate::hold;
use crate::hub::{Cx, Done, now};
use kr_wire::{Got, Why};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::time::{Instant, sleep};

const UP: &[u8] = b"\x1b[A";
const DOWN: &[u8] = b"\x1b[B";
const ESC: &[u8] = b"\x1b";
/// Puts a half-typed line aside, and brings it back.
const STASH: &[u8] = b"\x13";
const CLEAR: &[u8] = b"\x03";

type Follower = mpsc::WeakUnboundedSender<Msg>;

fn tell(me: &Follower, message: Msg) {
    if let Some(me) = me.upgrade() {
        let _ = me.send(message);
    }
}

/// Types a phone's message, told to the follower first, so that it knows it when Claude Code
/// writes it down. `id` is the row of a message that was held.
pub async fn type_told(
    cx: &Cx,
    screen: &Screen,
    me: &Follower,
    id: Option<String>,
    (text, files): (&str, &[String]),
    (draft, idle, send_now): (bool, bool, bool),
) -> Result<say::Said, hold::Closed> {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
    let held = id.is_some();
    let words = say::typed(text).trim().to_owned();
    let typed = Typed { serial, id, words, files: files.to_vec(), at: now() };
    let (heard, told) = oneshot::channel();
    tell(me, Msg::Typing(typed, heard));
    let _ = told.await;
    let said = say::message(cx, screen, text, files, draft, idle, send_now).await;
    let in_box = match said {
        Ok(say::Said::Sent) => return said,
        // A held message would be there twice, so the box is emptied of it where that is sure.
        Ok(say::Said::Kept) if held => !say::take_out(cx, screen, idle).await,
        _ => false,
    };
    tell(me, Msg::Unsent { serial, in_box });
    said
}

/// What waits in Claude Code's queue, once what a phone sent just before is written down.
async fn waiting(me: &Follower) -> Waiting {
    let end = Instant::now() + say::DRAW;
    loop {
        let (reply, answer) = oneshot::channel();
        tell(me, Msg::Queue(reply));
        let Ok(waiting) = answer.await else { return Waiting::default() };
        if !waiting.coming || Instant::now() > end {
            return waiting;
        }
        sleep(Duration::from_millis(100)).await;
    }
}

/// Takes what waits into the box, stops Claude Code and clears the box. `cleared` only if the box
/// got those words and still has exactly them: nothing else is cleared. What somebody left in the
/// box at the desk is put aside and stays. False once Claude Code isn't in front.
async fn take_back(
    cx: &Cx,
    screen: &Screen,
    me: &Follower,
    last: &str,
    cleared: &mut bool,
) -> Result<bool, hold::Closed> {
    // While messages wait, an empty box says how to take them back. What else stands there is
    // somebody's and is put aside. Where a draft is put aside already, that would lose it, so
    // then only Claude Code's own Esc is left, as at the desk.
    let theirs = |held: String| held != "❯" && !held.contains("pressuptoeditqueued");
    let rows = screen.rows();
    let aside = screen::prompt(&rows).is_some_and(theirs);
    if aside && say::stashed(&rows) {
        return screen.type_in(cx, ESC).await;
    }
    if aside {
        if !screen.type_in(cx, STASH).await? {
            return Ok(false);
        }
        sleep(Duration::from_millis(150)).await;
    }
    if !screen.type_in(cx, UP).await? {
        return Ok(false);
    }
    // Claude Code writes down each message that it takes back.
    let end = say::tail(&say::typed(last));
    let until = Instant::now() + say::DRAW;
    let mut back = None;
    while back.is_none() && Instant::now() < until {
        sleep(Duration::from_millis(100)).await;
        if waiting(me).await.queued.is_empty() {
            let has = |held: &String| held.ends_with(&end) || say::pasted_in(held);
            back = screen::prompt(&screen.rows()).filter(has);
        }
    }
    // Up did something else, such as recall an earlier message: undo it.
    if back.is_none() && !screen.type_in(cx, DOWN).await? {
        return Ok(false);
    }
    if !screen.type_in(cx, ESC).await? {
        return Ok(false);
    }
    sleep(Duration::from_millis(500)).await;
    // Only with the words in the box: on an empty one this key is the first of two that quit.
    if back.is_some() && screen::prompt(&screen.rows()) == back {
        *cleared = screen.type_in(cx, CLEAR).await?;
    }
    if aside {
        sleep(Duration::from_millis(200)).await;
        screen.type_in(cx, STASH).await?;
    }
    Ok(true)
}

async fn press_stop(
    cx: &Cx,
    screen: &Screen,
    me: &Follower,
    keyboard: &Mutex<()>,
) -> Result<bool, hold::Closed> {
    // Nothing else is being typed once this has the keyboard, and then it is known what waits.
    let _turn = keyboard.lock().await;
    let waiting = waiting(me).await;
    // Where a dialog takes the keys, Up moves in it.
    let Some(last) = waiting.queued.last().filter(|_| screen::input(&screen.rows())) else {
        return screen.type_in(cx, ESC).await;
    };
    let mut cleared = false;
    tell(me, Msg::Taking);
    let pressed = take_back(cx, screen, me, last, &mut cleared).await;
    tell(me, Msg::Took { cleared });
    pressed
}

impl Follow {
    /// The stop button.
    pub(super) fn stop(&mut self, done: Done) {
        // An app from before shows a held message as one that waits, with no way to send it.
        self.press_esc(self.cx.shows_held(), done);
    }

    /// A bare Esc from a phone. An app that sends that for Stop would start at once what waits, so
    /// at the prompt of a turn that runs it is Stop.
    pub(super) fn escape(&mut self, done: Done) {
        // After a restart only the screen may say that a turn runs.
        let rows = self.screen.rows();
        let turn = (self.working.is_some() || say::turns(&rows)) && screen::input(&rows);
        self.press_esc(turn && self.cx.shows_held(), done);
    }

    /// `holds`: what waits is kept back.
    fn press_esc(&mut self, holds: bool, done: Done) {
        let (cx, screen, me) = (self.cx.clone(), self.screen.clone(), self.me.clone());
        let keyboard = Arc::clone(&self.keyboard);
        tokio::spawn(async move {
            let pressed = match holds {
                true => press_stop(&cx, &screen, &me, &keyboard).await,
                false => screen.type_in(&cx, ESC).await,
            };
            let got = match pressed {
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
        let Some(conversation) = self.conversation() else {
            let text = "Claude Code hasn't said yet which conversation this is.";
            let _ = done.send(no(Why::NotNow, text));
            return;
        };
        let (draft, idle) = (self.draft(), self.working.is_none());
        self.submitted = now();
        let (cx, screen, me) = (self.cx.clone(), self.screen.clone(), self.me.clone());
        let (keyboard, id) = (Arc::clone(&self.keyboard), id.to_owned());
        tokio::spawn(async move {
            let _turn = keyboard.lock().await;
            // Claimed with the keyboard in hand, so no stop comes between this and the typing.
            let message = match cx.claim(&id, &conversation) {
                Ok(message) => message,
                Err(not_now) => {
                    let _ = done.send(not_now);
                    return;
                }
            };
            let files = message.send["files"].as_array().into_iter().flatten();
            let files: Vec<String> =
                files.filter_map(|file| file.as_str()).map(str::to_owned).collect();
            let what = (message.text.as_str(), files.as_slice());
            let said = type_told(&cx, &screen, &me, Some(id), what, (draft, idle, false)).await;
            let _ = done.send(say::got(said));
        });
    }
}
