// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a phone or `kr` can ask for. Each call ends here in one match.

use super::session::{Act, Done, Mail};
use super::{Hub, Who};
use crate::agents::no;
use kr_wire::{Call, Got, SessionState, Why};
use std::sync::Arc;
use tokio::sync::oneshot;

pub(super) async fn call(hub: &Arc<Hub>, who: &Who, call: Call) -> Got {
    match call {
        Call::Say { session, front, text, files, when } => {
            hub.act(&session, front, Act::Say { text, files, when }).await
        }
        Call::Run { session, front, command, value } => {
            hub.act(&session, front, Act::Run { command, value }).await
        }
        Call::Press { session, front, keys } => hub.act(&session, front, Act::Press { keys }).await,
        Call::MoveCursor { session, front, to } => {
            hub.act(&session, front, Act::MoveCursor { to }).await
        }
        Call::Scroll { session, front, rows } => {
            hub.act(&session, front, Act::Scroll { rows }).await
        }
        Call::Output { session, item } => {
            hub.mail(&session, |done| Mail::Output { item, done }).await
        }
        Call::Close { session } => hub.mail(&session, |done| Mail::Close { done }).await,
        Call::Older { session, before, limit } => match hub.state().sessions.get(&session) {
            Some(live) => {
                let (items, older) = live.talk.before(before, limit.min(500) as usize);
                Got::Items { items, older }
            }
            None => gone(),
        },
        Call::Seen { session } => {
            hub.update(&session, |session| {
                if matches!(session.state, SessionState::Finished { .. }) {
                    session.state = SessionState::Idle;
                }
            });
            Got::Done
        }
        Call::Answer { ask, answer } => hub.answer(who, &ask, answer).await,
        Call::Ping => Got::Done,
        // `link` follows conversations for its own phone and never passes these on.
        Call::Follow { .. } | Call::Unfollow { .. } => Got::Done,
        Call::Start { .. }
        | Call::Folders { .. }
        | Call::Phones
        | Call::RemovePhone { .. }
        | Call::Leave { .. }
        | Call::SetPush { .. }
        | Call::SetSettings { .. }
        | Call::Rename { .. }
        | Call::AppSeen { .. }
        | Call::Unknown => no(Why::Unsupported, "This version of kr can't do that yet."),
    }
}

impl Hub {
    async fn act(&self, session: &str, front: u64, act: Act) -> Got {
        self.mail(session, |done| Mail::ToFront { front, act, done }).await
    }

    async fn mail(&self, session: &str, letter: impl FnOnce(Done) -> Mail) -> Got {
        let Some(mail) = self.state().sessions.get(session).map(|live| live.mail.clone()) else {
            return gone();
        };
        let (done, got) = oneshot::channel();
        if mail.send(letter(done)).await.is_err() {
            return gone();
        }
        got.await.unwrap_or_else(|_| gone())
    }
}

fn gone() -> Got {
    no(Why::Gone, "This session has ended.")
}
