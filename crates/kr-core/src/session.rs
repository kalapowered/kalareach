// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

use crate::machines::MachineLink;
use crate::mailbox::Mailbox;
use crate::outbox::LONGEST;
use crate::remote::Tell;
use crate::shared::Shared;
use crate::store::random_name;
use crate::talk::{Talk, TalkNews};
use crate::trouble::{Trouble, surprise};
use kr_wire::{Call, Failure, FileRef, Got, Item, PaletteCommand, ScreenText, Session, Why};
use std::sync::Arc;
use std::time::Duration;

/// What the app shows of a conversation. Called from any thread, in order.
#[uniffi::export(with_foreign)]
pub trait ConversationListener: Send + Sync {
    /// New and changed items. Replace those with the same id and keep them sorted by `place`.
    /// `fresh`: these are all of them, so forget the rest. `older`: there are more before these.
    fn items(&self, items: Vec<Item>, fresh: bool, older: bool);

    /// What was said on this phone and isn't an item yet. Shown below the item that it names, or after all.
    fn sending(&self, sending: Vec<Sending>);

    /// The session itself changed: its state, its commands, the program in front.
    fn session(&self, session: Session);

    /// The text of a full-screen program such as nano, or nothing when there is none.
    fn screen(&self, screen: Option<ScreenText>);

    fn link(&self, link: MachineLink);

    fn ended(&self);
}

/// Follows a conversation until it is dropped.
#[derive(uniffi::Object)]
pub struct Conversation {
    shared: Arc<Shared>,
    machine: String,
    session: String,
    mailbox: Arc<Mailbox<TalkNews>>,
}

impl Conversation {
    pub(crate) fn new(
        shared: Arc<Shared>,
        machine: String,
        session: String,
        mailbox: Arc<Mailbox<TalkNews>>,
    ) -> Arc<Conversation> {
        Arc::new(Conversation { shared, machine, session, mailbox })
    }

    fn key(&self) -> (String, String) {
        (self.machine.clone(), self.session.clone())
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl Conversation {
    /// Gets items before the first one. They come through the listener.
    pub async fn older(&self) {
        let start = self.shared.model().talks.get(&self.key()).map(Talk::start);
        let first = start.as_ref().and_then(|(_, first)| *first);
        let call = Call::Older {
            session: self.session.clone(),
            before: first.unwrap_or(u64::MAX),
            limit: 60,
        };
        let got = self.shared.call(&self.machine, call, Duration::from_secs(15)).await;
        if let Ok(Got::Items { items, older }) = got
            && let Some(talk) = self.shared.model().talks.get_mut(&self.key())
            // It may have started again meanwhile, and these would leave a hole behind them.
            && start == Some(talk.start())
        {
            talk.take_older(items, older);
        }
    }

    /// The whole output of a `Ran` item.
    pub async fn output(&self, item: String) -> Result<String, Trouble> {
        let call = Call::Output { session: self.session.clone(), item };
        match self.shared.call(&self.machine, call, Duration::from_secs(20)).await? {
            Got::Text { text } => Ok(text),
            other => Err(surprise(other)),
        }
    }

    /// The person has seen the end, so "finished" becomes "idle".
    pub fn seen(&self) {
        self.shared.send_quietly(&self.machine, Call::Seen { session: self.session.clone() });
    }

    /// Sends something again that failed. `front` is `Session.front` as the screen shows it when
    /// the person taps, as for [`Core::say`](crate::Core): a sentence for an agent never goes to a
    /// program that came to the front without the person seeing it.
    pub fn retry(&self, sending: String, front: u64) {
        let mut model = self.shared.model();
        let now = model.machine(&self.machine).and_then(|record| record.session(&self.session));
        let now = now.filter(|now| now.front == front).cloned();
        let Some(out) = model.outbox.get(&sending) else { return };
        // What was too long to send still is.
        if out.text.len() > LONGEST || out.failed.take().is_none() {
            return;
        }
        // A new key: the machine remembers what it replied to the old one.
        out.key = random_name();
        // For anything else it keeps the number that it had, and the machine refuses it.
        if out.fits(now.as_ref()) {
            out.front = front;
        }
        (out.after, out.sent, out.shown, out.taken) = (None, None, false, false);
        // It goes out behind what was said since, also when it is sent again after a restart.
        model.outbox.put_last(&sending);
        model.tell_sending(&self.machine, &self.session);
        self.shared.say(&model, &sending);
        drop(model);
        self.shared.save_outbox();
    }

    /// Takes back something that wasn't sent, or that failed. What has gone out and may have
    /// arrived stays.
    pub fn cancel(&self, sending: String) {
        let mut model = self.shared.model();
        let gone = model
            .outbox
            .get(&sending)
            .is_some_and(|out| out.failed.is_some() || out.sent.is_none());
        if gone {
            let held = model
                .outbox
                .remove(&sending)
                .filter(|out| out.failed.as_ref().is_some_and(|failed| failed.why == Why::Held));
            model.tell_sending(&self.machine, &self.session);
            self.shared.tell(&self.machine, Tell::Cancel(sending));
            let now = model.machine(&self.machine).and_then(|r| r.session(&self.session));
            let now = now.and_then(|now| Some((now.front, now.app.as_deref()?)));
            // Its file waits to be opened there, and the person no longer wants that. In any other
            // program nothing waits for it.
            if let (Some(out), Some((front, app))) = (held, now)
                && out.front == front
            {
                let command = format!("{app}/forget");
                let session = self.session.clone();
                let forget = Call::Run { session, front, command, value: None };
                self.shared.send_quietly(&self.machine, forget);
            }
            drop(model);
            self.shared.save_outbox();
        }
    }

    pub fn stop(&self) {
        self.mailbox.stop();
        let mut model = self.shared.model();
        let unwatched = model.talks.get_mut(&self.key()).is_some_and(|talk| {
            talk.unwatch(&Arc::downgrade(&self.mailbox));
            !talk.watched()
        });
        // Under the lock, so that this can't come after the following of a new watch.
        if unwatched {
            self.shared.tell(&self.machine, Tell::Unfollow(self.session.clone()));
        }
    }
}

impl Drop for Conversation {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Something the person said that the machine hasn't confirmed.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct Sending {
    pub id: String,
    pub text: String,
    pub files: Vec<Attachment>,
    /// Nothing while it is on its way.
    pub failed: Option<Failure>,
    /// It waits for the computer to be reached: nothing of it has left this phone, so it can still
    /// be taken back.
    pub waiting: bool,
    /// What it was for is in front, so "Send again" makes sense: that very program, or the shell's
    /// prompt. Another one would take the words for something else: a shell would run them.
    #[uniffi(default = true)]
    pub again: bool,
    /// Where it stands once it has failed: below the last item that has this `place` or one before
    /// it. Nothing: below all of them.
    #[uniffi(default = None)]
    pub after: Option<u64>,
}

/// A file from this phone that is on the machine now.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, uniffi::Record)]
pub struct Attachment {
    /// As the person sees it: "file1.txt". In the text it is "[file1.txt]".
    pub name: String,
    pub file: FileRef,
}

/// A command with its place in this phone's palette. `Core::palette` gives the pinned ones first in
/// the person's order, then the most used, and the hidden ones last.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct PaletteEntry {
    pub command: PaletteCommand,
    pub pinned: bool,
    pub hidden: bool,
    /// It has a place in the row of buttons. A shell alias gets one only when it is pinned, was
    /// used here, or the machine puts it at the start.
    #[uniffi(default = true)]
    pub row: bool,
}

#[uniffi::export(with_foreign)]
pub trait TransferProgress: Send + Sync {
    /// Return false to stop.
    fn progress(&self, done: u64, total: u64) -> bool;
}
