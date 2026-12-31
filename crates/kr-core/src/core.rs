// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

use crate::account;
use crate::calls::{Done, Waiting};
use crate::direct;
use crate::machines::{MachineCard, MachineLink, MachinesListener, MachinesNews, Watch};
use crate::mailbox::Mailbox;
use crate::model::{button_of, now};
use crate::net::Net;
use crate::outbox::{LONGEST, Outgoing, Unconfirmed};
use crate::pairing::{self, PairListener};
use crate::palette::does;
use crate::push::{self, PushToken};
use crate::remote::Tell;
use crate::session::{
    Attachment, Conversation, ConversationListener, PaletteEntry, TransferProgress,
};
use crate::shared::{self, Shared};
use crate::store::{Folder, KeptPhone, Secrets, random_name};
use crate::talk::TalkNews;
use crate::terminal::{self, RemoteTerminal, TerminalScreen};
use crate::trouble::{Trouble, done, surprise};
use crate::web::{self, WebApp};
use kr_wire::{
    Answer, Call, Failure, Got, MachineSettings, Phone, Secret, SessionKind, TermSize, When, Why,
};
use std::future::Future;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::runtime::Runtime;
use tokio::sync::Notify;
use tokio::time::sleep;

/// An answer to an ask gives up after this.
const ANSWER: Duration = Duration::from_secs(20);
/// Keys and scrolling are only worth something now.
const NOW: Duration = Duration::from_secs(10);
const ASKING: Duration = Duration::from_secs(20);
/// For what a button does: the person waits on it, and it must not run long after they gave up.
const TAPPED: Duration = Duration::from_secs(5);

/// Small secrets, kept by the Keychain or the Keystore. The notification extensions read them too.
#[uniffi::export(with_foreign)]
pub trait SecretStore: Send + Sync {
    /// Nothing only when there is certainly no such secret, because the core then makes a new one.
    /// Throw when the store can't be read now.
    fn load(&self, name: String) -> Result<Option<Vec<u8>>, Unreadable>;
    /// False if it couldn't be kept.
    fn save(&self, name: String, value: Vec<u8>) -> bool;
    fn delete(&self, name: String);
}

/// The Keychain or the Keystore can't be read now, for example before the first unlock after the
/// phone started.
#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum Unreadable {
    #[error("This phone's storage can't be read yet. Unlock the phone and try again.")]
    Locked,
}

impl From<uniffi::UnexpectedUniFFICallbackError> for Unreadable {
    fn from(_: uniffi::UnexpectedUniFFICallbackError) -> Unreadable {
        Unreadable::Locked
    }
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct CoreSetup {
    /// A folder of the app's own for the list of machines and the last state.
    pub folder: String,
    /// "Riley's iPhone"
    pub phone: String,
    /// "iOS 27.2"
    pub system: String,
    /// "0.1.0 (122700)"
    pub version: String,
}

/// The core that is running in this process, so that an answer from a notification can go over its
/// connections, or over its endpoint while the app is behind. A second endpoint with the same key
/// would take the first one's place at the relay.
static RUNNING: Mutex<Weak<Shared>> = Mutex::new(Weak::new());

pub(crate) fn running() -> Option<Arc<Shared>> {
    RUNNING.lock().unwrap_or_else(|p| p.into_inner()).upgrade()
}

/// One for the whole app.
#[derive(uniffi::Object)]
pub struct Core {
    pub(crate) shared: Arc<Shared>,
    changed_network: Arc<Notify>,
    runtime: Option<Runtime>,
}

impl Drop for Core {
    fn drop(&mut self) {
        let mut running = RUNNING.lock().unwrap_or_else(|p| p.into_inner());
        if running.ptr_eq(&Arc::downgrade(&self.shared)) {
            *running = Weak::new();
        }
        drop(running);
        self.shared.save_now();
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl Core {
    /// Quick: reads the last state and connects to nothing.
    #[uniffi::constructor]
    pub fn new(setup: CoreSetup, keep: Arc<dyn SecretStore>) -> Result<Arc<Core>, Trouble> {
        let folder = Folder::new(&setup.folder)?;
        let secrets = Secrets::new(keep);
        let key = shared::install_key(&folder, &secrets)?;
        let (name, system) = (setup.phone.clone(), setup.system.clone());
        // Only an answer from a notification needs this, and it can do without.
        let _ = secrets.set_phone(&KeptPhone { name, system, version: setup.version.clone() });
        // Downloads are for now. What an earlier start brought over goes.
        let _ = std::fs::remove_dir_all(folder.path("downloads"));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("kr-core")
            .enable_all()
            .build()
            .map_err(|_| Trouble::here("KalaReach couldn't start."))?;
        let handle = runtime.handle().clone();
        let shared = Shared::new(setup, folder, secrets, Net::new(key), handle);
        *RUNNING.lock().unwrap_or_else(|p| p.into_inner()) = Arc::downgrade(&shared);
        let changed_network = Arc::new(Notify::new());
        let (changes, theirs) = (changed_network.clone(), shared.clone());
        shared.handle.spawn(async move {
            // A change that comes while one is being looked at is looked at afterwards.
            loop {
                changes.notified().await;
                theirs.network_changed().await;
            }
        });
        shared.handle.spawn(account::keep_fresh(shared.clone()));
        Ok(Arc::new(Core { shared, changed_network, runtime: Some(runtime) }))
    }

    /// The app came to the front (connect to every machine) or went away (close cleanly).
    pub fn active(&self, active: bool) {
        if active && !*self.shared.active.borrow() {
            self.shared.net.moved();
        }
        if self.shared.active.send_replace(active) == active {
            return;
        }
        if active {
            push::retry(&self.shared);
            // The phone may have slept, and then the connections that look open are not.
            self.changed_network.notify_one();
        } else {
            // The system may end the app from here on: what is connected was seen until now.
            self.shared.seen_now();
            self.shared.save_now();
            let shared = self.shared.clone();
            self.shared.handle.spawn(async move {
                // The connections say goodbye first.
                sleep(Duration::from_millis(300)).await;
                shared.net.close_if(|| !*shared.active.borrow()).await;
            });
        }
    }

    /// Wi-Fi and mobile data changed places, or the last network went (`online` is false) or came.
    pub fn network_changed(&self, online: bool) {
        self.shared.set_online(online);
        self.shared.net.moved();
        self.changed_network.notify_one();
    }

    /// The machines that don't have what they need yet to send this phone notifications.
    pub fn push_waiting(&self) -> Vec<String> {
        push::waiting(&self.shared)
    }

    /// Notifications are being set up: the app shouldn't close the connections just yet.
    pub fn push_busy(&self) -> bool {
        push::busy(&self.shared)
    }

    /// What the person said that no computer has confirmed. An app that is left stays awake a
    /// while for what can still get there, and says what didn't.
    pub fn unconfirmed(&self) -> Vec<Unconfirmed> {
        self.shared.model().outbox.unconfirmed()
    }

    // The first screen.

    /// Every machine with its sessions and what waits for an answer. The listener gets the list at
    /// once, as it was last time, and again whenever something in it changes.
    pub fn watch_machines(&self, listener: Arc<dyn MachinesListener>) -> Arc<Watch> {
        let mailbox = Arc::new(Mailbox::new(move |news| match news {
            MachinesNews::List(machines) => listener.machines(machines),
            MachinesNews::AskOver { machine, ask, over } => listener.ask_over(machine, ask, over),
        }));
        self.shared.model().watch(Arc::downgrade(&mailbox));
        Arc::new(Watch { mailbox })
    }

    pub fn machines(&self) -> Vec<MachineCard> {
        self.shared.model().cards()
    }

    /// Takes a scanned link, a pasted one, or a typed code, and gives the machine's id.
    pub async fn pair(
        &self,
        code: String,
        listener: Arc<dyn PairListener>,
    ) -> Result<String, Trouble> {
        let shared = self.shared.clone();
        self.on_runtime(async move { pairing::pair(shared, &code, listener).await }).await
    }

    /// Forgets the machine here at once, and tells it to forget this phone when it can.
    pub async fn remove_machine(&self, machine: String) -> Result<(), Trouble> {
        let shared = self.shared.clone();
        self.on_runtime(async move {
            account::removed_here(&shared, &machine);
            shared.remove_machine(&machine)?;
            // The account page no longer has it as added.
            account::tell(&shared);
            push::forget(&shared, &machine).await;
            Ok(())
        })
        .await
    }

    pub async fn rename_machine(&self, machine: String, name: String) -> Result<(), Trouble> {
        let call = Call::Rename { name: name.clone() };
        done(self.shared.call(&machine, call, ASKING).await?)?;
        self.shared.name_machine(&machine, &name);
        self.shared.update(|model| {
            if let Some(record) = model.machine(&machine) {
                record.machine.name = name;
            }
        });
        Ok(())
    }

    pub async fn set_settings(
        &self,
        machine: String,
        settings: MachineSettings,
    ) -> Result<(), Trouble> {
        let call = Call::SetSettings { settings: settings.clone() };
        done(self.shared.call(&machine, call, ASKING).await?)?;
        self.shared.update(|model| {
            if let Some(record) = model.machine(&machine) {
                record.machine.settings = settings;
            }
        });
        Ok(())
    }

    /// The phones that can get into a machine.
    pub async fn phones(&self, machine: String) -> Result<Vec<Phone>, Trouble> {
        match self.shared.call(&machine, Call::Phones, ASKING).await? {
            Got::Phones { phones } => Ok(phones),
            other => Err(surprise(other)),
        }
    }

    /// Also works from a notification, while the app isn't in front.
    pub async fn remove_phone(&self, machine: String, phone: String) -> Result<(), Trouble> {
        let call = Call::RemovePhone { phone };
        if *self.shared.active.borrow() {
            return done(self.shared.call(&machine, call, ASKING).await?);
        }
        let shared = self.shared.clone();
        self.on_runtime(async move { direct::alone(&shared, &machine, call, ASKING).await }).await
    }

    // Sessions.

    /// Starts a program, or a plain shell, and gives the session's id.
    pub async fn start(
        &self,
        machine: String,
        app: Option<String>,
        folder: Option<String>,
        window: bool,
    ) -> Result<String, Trouble> {
        if let Some(app) = &app {
            self.shared.model().order.used(&button_of(app), 0, now());
        }
        let call = Call::Start { app, folder, window };
        // The computer may wait ten seconds for the window it was asked for before it starts.
        let wait = if window { TAPPED + Duration::from_secs(10) } else { TAPPED };
        match self.shared.call(&machine, call, wait).await? {
            Got::Started { session } => {
                // The reply and the news of the session travel apart, and whoever opens it at
                // once must find it.
                self.shared.listed(&machine, &session).await;
                Ok(session)
            }
            other => Err(surprise(other)),
        }
    }

    pub async fn close(&self, machine: String, session: String) -> Result<(), Trouble> {
        done(self.shared.call(&machine, Call::Close { session }, ASKING).await?)
    }

    /// Folders to start in: the recent ones, or those that begin with `like`.
    pub async fn folders(&self, machine: String, like: String) -> Result<Vec<String>, Trouble> {
        match self.shared.call(&machine, Call::Folders { like }, NOW).await? {
            Got::Folders { folders } => Ok(folders),
            other => Err(surprise(other)),
        }
    }

    /// How the app draws its terminal now. Call it at the start and when it changes, so that a
    /// program that asks a session for its colours is told what the person looks at.
    pub fn appearance(&self, dark: bool) {
        self.shared.set_appearance(dark);
    }

    /// The person has seen that this program can be started here now.
    pub fn app_seen(&self, machine: String, app: String) {
        self.shared.update(|model| {
            if let Some(record) = model.machine(&machine) {
                record.apps.iter_mut().filter(|a| a.id == app).for_each(|a| a.new = false);
            }
        });
        self.send(&machine, Call::AppSeen { app }, ASKING);
    }

    /// Follows a session's conversation for as long as the watch lives.
    pub fn watch_conversation(
        &self,
        machine: String,
        session: String,
        listener: Arc<dyn ConversationListener>,
    ) -> Arc<Conversation> {
        let mailbox = Arc::new(Mailbox::new(move |news| match news {
            TalkNews::Items { items, fresh, older } => listener.items(items, fresh, older),
            TalkNews::Sending(sending) => listener.sending(sending),
            TalkNews::Session(session) => listener.session(*session),
            TalkNews::Screen(screen) => listener.screen(screen),
            TalkNews::Link(link) => listener.link(link),
            TalkNews::Ended => listener.ended(),
        }));
        {
            let mut model = self.shared.model();
            let record = model.machine(&machine);
            let link = record.as_ref().map(|r| r.link());
            let known = record.and_then(|r| r.session(&session).cloned());
            let talk = self.shared.talk(&mut model, &machine, &session);
            talk.watch(Arc::downgrade(&mailbox));
            let (items, older) = (talk.items.clone(), talk.older);
            let screen = talk.screen.clone();
            mailbox.post(TalkNews::Items { items, fresh: true, older });
            mailbox.post(TalkNews::Sending(model.sending(&machine, &session)));
            if let Some(screen) = screen {
                mailbox.post(TalkNews::Screen(Some(screen)));
            }
            match known {
                Some(known) => mailbox.post(TalkNews::Session(Box::new(known))),
                None if link == Some(MachineLink::Connected) => mailbox.post(TalkNews::Ended),
                None => {}
            }
            if let Some(link) = link {
                mailbox.post(TalkNews::Link(link));
            }
            // Under the lock, so that the unfollowing of another watch can't come after it.
            self.shared.tell(&machine, Tell::Follow(session.clone()));
        }
        Conversation::new(self.shared.clone(), machine, session, mailbox)
    }

    pub fn terminal(
        &self,
        machine: String,
        session: String,
        fits: TermSize,
        screen: Arc<dyn TerminalScreen>,
    ) -> Arc<RemoteTerminal> {
        terminal::open(self.shared.clone(), machine, session, fits, screen)
    }

    // `front` in the next five is `Session.front` from the session that the screen showed when the
    // person tapped. If another program is in front by then, the machine refuses.

    /// Sends what the person wrote. It is in the conversation at once, as "sending", and comes back
    /// from the machine as an item. Files are paths on the machine, from `upload`.
    pub fn say(
        &self,
        machine: String,
        session: String,
        front: u64,
        text: String,
        files: Vec<Attachment>,
        when: When,
    ) {
        let failed = (text.len() > LONGEST)
            .then(|| Failure { why: Why::TooBig, text: "That is too long to send.".into() });
        let mut model = self.shared.model();
        let prompt = model.was_prompt(&machine, &session, front);
        let now = model.machine(&machine).and_then(|record| record.session(&session));
        let agent = now.is_some_and(|now| now.front == front && now.kind == SessionKind::Agent);
        let out = Outgoing {
            id: random_name(),
            key: random_name(),
            machine,
            session,
            front,
            prompt,
            agent,
            text,
            files,
            when,
            failed,
            after: None,
            sent: None,
            shown: false,
            taken: false,
        };
        let (id, machine, session) = (out.id.clone(), out.machine.clone(), out.session.clone());
        // The screen's conversation, so that this shows in it at once.
        self.shared.talk(&mut model, &machine, &session);
        model.outbox.0.push(out);
        if self.shared.remote(&machine).is_err() {
            let text = Trouble::not_paired(&model.name_of(&machine)).to_string();
            if let Some(out) = model.outbox.get(&id) {
                out.failed = Some(Failure { why: Why::Gone, text });
            }
        }
        model.settle(&machine, &session);
        model.tell_sending(&machine, &session);
        if model.outbox.get(&id).is_some_and(|out| out.failed.is_none()) {
            self.shared.say(&model, &id);
        }
        drop(model);
        self.shared.save_outbox();
    }

    /// Runs a command of the palette, with what the person picked or filled in.
    pub async fn run(
        &self,
        machine: String,
        session: String,
        front: u64,
        command: String,
        value: Option<String>,
    ) -> Result<(), Trouble> {
        {
            let mut model = self.shared.model();
            let known = model.machine(&machine).and_then(|r| r.session(&session));
            let here = known.as_ref().is_some_and(|session| session.front == front);
            let known = known.and_then(|s| s.commands.iter().find(|c| c.id == command));
            // Stop, and what is done to one message, say nothing of the buttons.
            let button = here && known.is_some() && does(&command) != Some("stop");
            let before = known.map_or(0, |known| known.used);
            model.order.used(&command, before, now());
            if button {
                model.order.stay(&(machine.clone(), session.clone()));
            }
        }
        self.shared.save_soon();
        if value.as_ref().is_some_and(|value| value.len() > LONGEST) {
            let text = "That is too long to send.".into();
            return Err(Trouble::Refused { why: Why::TooBig, text });
        }
        let opens = does(&command) == Some("save-open");
        let call = Call::Run { session: session.clone(), front, command, value };
        done(self.shared.call(&machine, call, TAPPED).await?)?;
        // The message that waited for this has gone in now, so it doesn't show as failed any more.
        if opens {
            self.shared.drop_held(&machine, &session, front);
        }
        Ok(())
    }

    /// Types a password at the question that `Session.password` numbers. The words are kept
    /// nowhere: not in the outbox, not on this phone's disk and not in the conversation. When the
    /// question is gone, nothing is typed and the error says so.
    pub async fn password(
        &self,
        machine: String,
        session: String,
        prompt: u64,
        text: String,
    ) -> Result<(), Trouble> {
        let call = Call::Password { session, prompt, text: Secret(text) };
        done(self.shared.call(&machine, call, NOW).await?)
    }

    /// Keys for a full-screen program: "up", "ctrl+o", "enter", "x".
    pub fn press(&self, machine: String, session: String, front: u64, keys: Vec<String>) {
        self.send(&machine, Call::Press { session, front, keys }, NOW);
    }

    pub fn move_cursor(&self, machine: String, session: String, front: u64, row: u32, col: u32) {
        let to = kr_wire::Spot { row, col };
        self.send(&machine, Call::MoveCursor { session, front, to }, NOW);
    }

    pub fn scroll(&self, machine: String, session: String, front: u64, rows: i32) {
        self.send(&machine, Call::Scroll { session, front, rows }, NOW);
    }

    // Asks.

    /// Answers a permission or a question. If somebody was faster, the error says who and what.
    pub async fn answer(
        &self,
        machine: String,
        ask: String,
        answer: Answer,
    ) -> Result<(), Trouble> {
        done(self.shared.call(&machine, Call::Answer { ask, answer }, ANSWER).await?)
    }

    // The palette's order. Kept on this phone, by app.

    /// For a session that was just opened: what was used since it was last open takes its new
    /// place. Call it once for as long as the session stays open, and `palette` after that.
    pub fn open_palette(&self, machine: String, session: String) -> Vec<PaletteEntry> {
        self.shared.model().order.open(&(machine.clone(), session.clone()), now());
        self.shared.save_soon();
        self.palette(machine, session)
    }

    /// The palette of a session that is open. Use doesn't move anything until the session is
    /// opened again or another program comes to the front. Before the first use, a command that
    /// is new gets the place that is its own, after that the last one.
    pub fn palette(&self, machine: String, session: String) -> Vec<PaletteEntry> {
        let mut model = self.shared.model();
        let (app, commands) = model
            .machine(&machine)
            .and_then(|r| r.session(&session))
            .map(|s| (s.app.clone(), s.commands.clone()))
            .unwrap_or_default();
        model.order.entries((machine, session), app.as_deref(), &commands)
    }

    pub fn pin(&self, command: String, pinned: bool) {
        self.shared.model().order.pin(command, pinned);
        self.shared.save_soon();
    }

    pub fn move_pin(&self, command: String, to: u32) {
        self.shared.model().order.move_pin(&command, to as usize);
        self.shared.save_soon();
    }

    pub fn hide(&self, command: String, hidden: bool) {
        self.shared.model().order.hide(command, hidden);
        self.shared.save_soon();
    }

    // Files and web apps.

    /// Brings a file on this phone to the session's machine.
    pub async fn upload(
        &self,
        machine: String,
        session: String,
        path: String,
        name: String,
        progress: Arc<dyn TransferProgress>,
    ) -> Result<Attachment, Trouble> {
        let shared = self.shared.clone();
        self.on_runtime(async move {
            crate::files::upload(&shared, &machine, session, path, name, progress).await
        })
        .await
    }

    /// Brings a file from a machine to this phone and gives its path here.
    pub async fn download(
        &self,
        machine: String,
        path: String,
        progress: Arc<dyn TransferProgress>,
    ) -> Result<String, Trouble> {
        let shared = self.shared.clone();
        self.on_runtime(
            async move { crate::files::download(&shared, &machine, path, progress).await },
        )
        .await
    }

    /// Makes a port of a machine's localhost reachable on this phone while the web app lives.
    pub async fn open_web_app(&self, machine: String, port: u16) -> Result<Arc<WebApp>, Trouble> {
        let shared = self.shared.clone();
        self.on_runtime(async move { web::open(shared, machine, port).await }).await
    }

    // Notifications.

    /// What Apple or Google gave the app, or nothing when the person turns notifications off. Call
    /// it at every start. The core registers it with our server and gives every machine its own
    /// pass and key, also machines that are paired later.
    pub async fn set_push_token(&self, token: Option<PushToken>) -> Result<(), Trouble> {
        let shared = self.shared.clone();
        self.on_runtime(async move { push::set_token(&shared, token).await }).await
    }

    /// Whether this phone is told when an agent has finished. It is, unless the person turned that
    /// off.
    pub fn notifies_finished(&self) -> bool {
        push::notifies_finished(&self.shared)
    }

    /// Turns that off or on at every computer. Questions and requests to allow still come.
    pub async fn set_notify_finished(&self, on: bool) -> Result<(), Trouble> {
        let shared = self.shared.clone();
        self.on_runtime(async move { push::set_notify_finished(&shared, on).await }).await
    }
}

impl Core {
    /// Sends something that has no result the person waits for.
    fn send(&self, machine: &str, call: Call, limit: Duration) {
        self.shared.tell(machine, Tell::Call(Waiting::within(call, limit, Done::Nothing)));
    }

    /// Runs on the core's own threads, and stops if the app stops waiting.
    pub(crate) async fn on_runtime<T: Send + 'static>(
        &self,
        work: impl Future<Output = Result<T, Trouble>> + Send + 'static,
    ) -> Result<T, Trouble> {
        struct Stop<T>(tokio::task::JoinHandle<T>);
        impl<T> Drop for Stop<T> {
            fn drop(&mut self) {
                self.0.abort();
            }
        }
        let mut task = Stop(self.shared.handle.spawn(work));
        (&mut task.0).await.map_err(|_| Trouble::here("KalaReach had a problem. Try again."))?
    }
}
