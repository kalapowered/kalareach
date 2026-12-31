// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What the core's parts share, and what the machines' messages change.

use crate::account::{self, Account};
use crate::calls::{BACK, Done, Waiting};
use crate::core::CoreSetup;
use crate::goodbye;
use crate::machines::{MachineLink, MachinesNews};
use crate::model::{Model, Network, Record, now};
use crate::net::Net;
use crate::outbox::{AGAIN, Outbox, Outgoing};
use crate::palette::Order;
use crate::push::{self, Push};
use crate::remote::{self, Remote, Tell};
use crate::store::{Folder, KeptMachine, Secrets};
use crate::talk::{Talk, TalkNews};
use crate::terminal::drawable;
use crate::trouble::Trouble;
use kr_net::iroh::SecretKey;
use kr_net::iroh::endpoint::Connection;
use kr_net::plain_name;
use kr_wire::{AskOver, Call, Event, Failure, Got, Machine, SessionKind, Why};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::sync::{Notify, oneshot, watch};
use tokio::time::{Instant, sleep, sleep_until, timeout};

/// How long something that the machine accepted waits for its item before it goes anyway.
const ITEM: Duration = Duration::from_secs(5);
const MACHINES: &str = "machines.json";
const PALETTE: &str = "palette.json";
const OUTBOX: &str = "outbox.json";
const TALKS: &str = "talk";
const TALKS_EVERY: Duration = Duration::from_secs(5);

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    machines: Vec<Record>,
    /// Removed here, and still to be told. Machine and pairing id.
    leaving: Vec<(String, String)>,
}

impl From<Vec<KeptMachine>> for Saved {
    /// What is left of the machines when the file is damaged. Their welcomes fill in the rest.
    fn from(kept: Vec<KeptMachine>) -> Saved {
        let machines = kept.into_iter().map(|kept| Record::new(kept.id, kept.name, kept.pairing));
        Saved { machines: machines.collect(), leaving: Vec::new() }
    }
}

/// What an alias stands for can hold a secret. The buttons are kept, the words come again with the
/// next connection.
fn forget_aliases(record: &mut Record) {
    let apps = record.apps.iter_mut().map(|app| (&app.id, &mut app.hint));
    let sessions = record.sessions.iter_mut().flat_map(|session| &mut session.commands);
    for (id, hint) in apps.chain(sessions.map(|command| (&command.id, &mut command.hint))) {
        if id.starts_with("alias/") {
            hint.clear();
        }
    }
}

pub(crate) struct Shared {
    pub setup: CoreSetup,
    pub folder: Folder,
    pub secrets: Secrets,
    pub net: Net,
    /// The app is in front.
    pub active: watch::Sender<bool>,
    pub handle: Handle,
    pub push: Push,
    /// Whether the app draws its terminal dark, once it has said.
    dark: Mutex<Option<bool>>,
    pub account: Account,
    /// Web app ports that the app is done with, on their way to closing.
    pub closing: Mutex<Vec<crate::web::Closing>>,
    /// For each computer, held by the one file that is on its way to it.
    uploading: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    model: Mutex<Model>,
    remotes: Mutex<HashMap<String, Remote>>,
    leaving: Mutex<Vec<(String, String)>>,
    changed_talks: Mutex<HashSet<(String, String)>>,
    save: Notify,
    /// Held while the files are written, so that an older state never follows a newer one.
    saving: Mutex<()>,
}

/// This phone's key, a new one with each install. A phone can keep secrets after its app is
/// deleted, but never the app's files, so an app without the list of machines is a new one.
pub(crate) fn install_key(folder: &Folder, secrets: &Secrets) -> Result<SecretKey, Trouble> {
    let new = folder.lacks(MACHINES);
    if new {
        secrets.forget()?;
    }
    let key = secrets.key()?;
    if new {
        folder.write(MACHINES, &Saved::default());
    }
    Ok(key)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn talk_file(machine: &str, session: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, session.as_bytes());
    format!("{TALKS}/{machine}-{}.json", data_encoding::HEXLOWER.encode(&digest.as_ref()[..16]))
}

impl Shared {
    pub(crate) fn new(
        setup: CoreSetup,
        folder: Folder,
        secrets: Secrets,
        net: Net,
        handle: Handle,
    ) -> Arc<Shared> {
        let saved: Saved = match folder.read(MACHINES) {
            Some(saved) => saved,
            // The list is there and can't be read. The secret store still knows the machines.
            None if folder.has(MACHINES) => Saved::from(secrets.machines().unwrap_or_default()),
            None => Saved::default(),
        };
        let order: Order = folder.read(PALETTE).unwrap_or_default();
        let outbox: Outbox = folder.read(OUTBOX).unwrap_or_default();
        let model = Model::new(saved.machines, order, outbox.restored());
        let shared = Arc::new(Shared {
            push: Push::new(&folder),
            dark: Mutex::default(),
            account: Account::load(&folder, &secrets),
            closing: Mutex::default(),
            uploading: Default::default(),
            setup,
            folder,
            secrets,
            net,
            active: watch::Sender::new(false),
            handle,
            model: Mutex::new(model),
            remotes: Mutex::default(),
            leaving: Mutex::new(saved.leaving.clone()),
            changed_talks: Mutex::default(),
            save: Notify::new(),
            saving: Mutex::default(),
        });
        let ids: Vec<String> =
            shared.model().machines.iter().map(|r| r.machine.id.clone()).collect();
        for id in &ids {
            shared.start_remote(id);
        }
        for (id, pairing) in saved.leaving {
            if ids.contains(&id) {
                // Paired again since.
                shared.not_leaving(&id);
            } else {
                shared.handle.spawn(goodbye::say(shared.clone(), id, pairing));
            }
        }
        shared.handle.spawn(saver(shared.clone()));
        shared
    }

    pub(crate) fn model(&self) -> MutexGuard<'_, Model> {
        lock(&self.model)
    }

    /// Changes the model, tells the screens and writes it down soon.
    pub(crate) fn update<R>(&self, change: impl FnOnce(&mut Model) -> R) -> R {
        let mut model = self.model();
        let result = change(&mut model);
        model.tell(|model| MachinesNews::List(model.cards()));
        drop(model);
        self.save_soon();
        result
    }

    pub(crate) fn save_soon(&self) {
        self.save.notify_one();
    }

    /// False if the list of machines couldn't be written.
    pub(crate) fn save_now(&self) -> bool {
        self.save(true)
    }

    /// `talks` also writes the conversations that changed.
    fn save(&self, talks: bool) -> bool {
        let _one = lock(&self.saving);
        let changed: Vec<(String, String)> =
            if talks { lock(&self.changed_talks).drain().collect() } else { Vec::new() };
        let (saved, order, outbox, talks) = {
            let model = self.model();
            let talks: Vec<_> = changed
                .iter()
                .filter(|key| model.keeps(&key.0))
                .filter_map(|key| {
                    Some((talk_file(&key.0, &key.1), model.talks.get(key)?.written()))
                })
                .collect();
            let mut machines = model.machines.clone();
            machines.iter_mut().for_each(forget_aliases);
            let saved = Saved { machines, leaving: lock(&self.leaving).clone() };
            (saved, model.order.clone(), model.kept_outbox(), talks)
        };
        let kept = self.folder.write(MACHINES, &saved);
        self.folder.write(PALETTE, &order);
        self.folder.write(OUTBOX, &outbox);
        for (file, written) in talks {
            self.folder.write(&file, &written);
        }
        kept
    }

    /// Writes down what was said, at once: the system may end the app at any moment, and what was
    /// taken back or sent must not be forgotten with it.
    pub(crate) fn save_outbox(&self) {
        let _one = lock(&self.saving);
        let outbox = self.model().kept_outbox();
        self.folder.write(OUTBOX, &outbox);
    }

    // Machines.

    pub(crate) fn remote(&self, machine: &str) -> Result<Remote, Trouble> {
        lock(&self.remotes)
            .get(machine)
            .cloned()
            .ok_or_else(|| Trouble::here("That computer isn't paired with this phone."))
    }

    /// Starts the task for a machine, in place of one that may be there.
    pub(crate) fn start_remote(self: &Arc<Shared>, machine: &str) {
        let remote = remote::start(self.clone(), machine.to_owned());
        let old = match remote {
            Some(remote) => lock(&self.remotes).insert(machine.to_owned(), remote),
            None => None,
        };
        if let Some(old) = old {
            let _ = old.tell.send(Tell::Forget);
        }
        self.say_again(machine);
    }

    /// Gives a machine's task what was said to it and hasn't arrived, in the order it was said.
    fn say_again(&self, machine: &str) {
        let model = self.model();
        let waiting = model.outbox.0.iter();
        for out in waiting.filter(|o| o.machine == machine && o.failed.is_none() && !o.taken) {
            self.say(&model, &out.id);
        }
    }

    pub(crate) fn tell(&self, machine: &str, tell: Tell) {
        if let Some(remote) = lock(&self.remotes).get(machine) {
            let _ = remote.tell.send(tell);
        }
    }

    pub(crate) fn remotes(&self) -> Vec<Remote> {
        lock(&self.remotes).values().cloned().collect()
    }

    /// The machine is there, or is still being looked for.
    pub(crate) fn within_reach(&self, machine: &str) -> bool {
        let remotes = lock(&self.remotes);
        remotes.get(machine).is_some_and(|r| {
            matches!(*r.link.borrow(), MachineLink::Connected | MachineLink::Connecting { .. })
        })
    }

    /// Asks a machine something and waits for its reply, over as many connections as it takes. The
    /// machine begins it within `limit` or not at all.
    pub(crate) async fn call(
        &self,
        machine: &str,
        call: Call,
        limit: Duration,
    ) -> Result<Got, Trouble> {
        let (answer, answered) = oneshot::channel();
        let waiting = Waiting::within(call, limit, Done::Reply(answer));
        self.reply(machine, waiting, answered).await
    }

    /// The same for what must be over by `end`, as a button of a notification: the machine begins
    /// it a moment before, or not at all.
    pub(crate) async fn call_by(
        &self,
        machine: &str,
        call: Call,
        end: Duration,
    ) -> Result<Got, Trouble> {
        let (answer, answered) = oneshot::channel();
        let waiting = Waiting::by(call, end.saturating_sub(BACK), end, Done::Reply(answer));
        self.reply(machine, waiting, answered).await
    }

    async fn reply(
        &self,
        machine: &str,
        waiting: Waiting,
        answered: oneshot::Receiver<Result<Got, Trouble>>,
    ) -> Result<Got, Trouble> {
        let remote = self.remote(machine)?;
        let left = waiting.until.map_or(0, |until| until.saturating_sub(now()));
        let gone = || Trouble::unreachable(&self.model().name_of(machine));
        remote.tell.send(Tell::Call(waiting)).map_err(|_| gone())?;
        // The task gives up by itself. This is for a task that is held up.
        match timeout(Duration::from_millis(left) + Duration::from_secs(1), answered).await {
            Ok(answered) => answered.map_err(|_| gone())?,
            // Whether it left is not known here, so nothing is said about what was done.
            Err(_) => Err(Trouble::no_answer(&self.model().name_of(machine), true)),
        }
    }

    /// Waits a moment for a session to be on a machine's list.
    pub(crate) async fn listed(&self, machine: &str, session: &str) {
        for _ in 0..150 {
            let known = self.model().machine(machine).is_some_and(|r| r.session(session).is_some());
            if known {
                return;
            }
            sleep(Duration::from_millis(20)).await;
        }
    }

    pub fn turn(&self, machine: &str) -> Arc<tokio::sync::Mutex<()>> {
        lock(&self.uploading).entry(machine.to_owned()).or_default().clone()
    }

    /// The connection to a machine, waiting for one if need be: `within` this long, or for as
    /// long as its first message is arriving. `stop` is asked while it waits.
    pub(crate) async fn connection(
        &self,
        machine: &str,
        within: Duration,
        mut stop: impl FnMut() -> bool,
    ) -> Result<Connection, Trouble> {
        let remote = self.remote(machine)?;
        let mut connection = remote.connection.clone();
        let _ = remote.tell.send(Tell::Hurry);
        let until = Instant::now() + within;
        let gone = || Trouble::unreachable(&self.model().name_of(machine));
        loop {
            // In this order: a try gives up its count only once its connection is there to see.
            let late = Instant::now() >= until && remote.answering.load(Ordering::SeqCst) == 0;
            // One that has closed stays here until its machine's task has seen it.
            let now = connection.borrow_and_update().clone();
            if let Some(connection) = now.filter(|now| now.close_reason().is_none()) {
                return Ok(connection);
            }
            if late {
                return Err(gone());
            }
            tokio::select! {
                changed = connection.changed() => changed.map_err(|_| gone())?,
                () = sleep(Duration::from_millis(250)) => if stop() {
                    return Err(Trouble::stopped());
                },
            }
        }
    }

    /// Forgets a machine here at once and tells it when it can.
    pub(crate) fn remove_machine(self: &Arc<Shared>, machine: &str) -> Result<(), Trouble> {
        let record = self.model().machine(machine).map(|r| (r.pairing.clone(), r.removed));
        let Some((pairing, removed)) = record else { return Ok(()) };
        // The secret store first: if it can't be changed now, nothing is.
        self.secrets.change_machines(|list| list.retain(|kept| kept.id != machine))?;
        if let Some(old) = lock(&self.remotes).remove(machine) {
            let _ = old.tell.send(Tell::Forget);
        }
        // A machine that doesn't know this phone needs no goodbye.
        let leaving = !removed && !pairing.is_empty();
        if leaving {
            lock(&self.leaving).push((machine.to_owned(), pairing.clone()));
        }
        self.update(|model| {
            model.machines.retain(|r| r.machine.id != machine);
            model.talks.retain(|key, _| key.0 != machine);
            model.outbox.0.retain(|out| out.machine != machine);
        });
        {
            let _saving = lock(&self.saving);
            self.forget_files(machine, &[]);
        }
        self.save_now();
        if leaving {
            self.handle.spawn(goodbye::say(self.clone(), machine.to_owned(), pairing));
        }
        Ok(())
    }

    pub(crate) fn is_leaving(&self, machine: &str, pairing: &str) -> bool {
        lock(&self.leaving).iter().any(|(id, p)| id == machine && p == pairing)
    }

    /// The machine has heard the goodbye of this pairing, or didn't know the phone anyway.
    pub(crate) fn left(&self, machine: &str, pairing: &str) {
        lock(&self.leaving).retain(|(id, p)| !(id == machine && p == pairing));
        self.save_soon();
    }

    /// Pairing again ends what was left to say goodbye to.
    pub(crate) fn not_leaving(&self, machine: &str) {
        lock(&self.leaving).retain(|(id, _)| id != machine);
    }

    /// What the connection to a machine came to. `shown` gets what phones see of that.
    pub(crate) fn set_link(
        &self,
        machine: &str,
        link: MachineLink,
        shown: &watch::Sender<MachineLink>,
    ) {
        let mut model = self.model();
        let Some(record) = model.machine(machine) else { return };
        // Seen when it connects, and until the moment it goes. Without a network of this phone's it
        // went before that.
        if record.network == Network::There
            && (matches!(link, MachineLink::Connected)
                || matches!(record.link, Some(MachineLink::Connected)))
        {
            record.seen = now();
        }
        let before = record.link();
        if !record.came_to(link) {
            return;
        }
        for (_, talk) in model.talks.iter_mut().filter(|(key, _)| key.0 == machine) {
            talk.behind();
        }
        self.show_link(&mut model, machine, &before, shown);
        drop(model);
        self.save_soon();
    }

    /// Shows how this phone stands with a machine, if that isn't what it was before.
    fn show_link(
        &self,
        model: &mut Model,
        machine: &str,
        before: &MachineLink,
        shown: &watch::Sender<MachineLink>,
    ) {
        let Some(link) = model.machine(machine).map(|record| record.link()) else { return };
        shown.send_if_modified(|shown| {
            let new = *shown != link;
            shown.clone_from(&link);
            new
        });
        for (key, talk) in model.talks.iter().filter(|(key, _)| key.0 == machine) {
            if link != *before {
                talk.tell(|| TalkNews::Link(link.clone()));
            }
            // What waits can be taken back while there is no connection.
            model.tell_sending(&key.0, &key.1);
        }
        if link != *before {
            model.tell(|model| MachinesNews::List(model.cards()));
        }
    }

    /// The phone's system says whether there is a network. What it says is shown at once: that a
    /// connection is dead shows only after many seconds.
    pub(crate) fn set_online(&self, online: bool) {
        let mut model = self.model();
        if model.offline != online {
            return;
        }
        model.offline = !online;
        if !online {
            model.lost_network = Some(Instant::now());
        }
        self.set_network(&mut model, |record| match online {
            // It was reached all the same.
            true if record.link() == MachineLink::Connected => Network::There,
            true => Network::Back,
            false => Network::Gone,
        });
        drop(model);
        self.save_soon();
    }

    fn set_network(&self, model: &mut Model, network: impl Fn(&Record) -> Network) {
        let machines: Vec<String> =
            model.machines.iter().map(|record| record.machine.id.clone()).collect();
        for id in machines {
            let Some(record) = model.machine(&id) else { continue };
            let (before, network) = (record.link(), network(record));
            if record.network == network {
                continue;
            }
            record.network = network;
            if before == MachineLink::Connected {
                record.seen = now();
            }
            if let Some(remote) = lock(&self.remotes).get(&id) {
                self.show_link(model, &id, &before, &remote.link);
            }
        }
    }

    pub(crate) fn online(&self) -> bool {
        !self.model().offline
    }

    /// A machine replied to what was sent to it at this time. If that was after the network went,
    /// there is one, whatever the phone's system says. A reply to something older may only have
    /// waited on its way.
    pub(crate) fn reached(&self, machine: &str, sent: Instant) {
        let mut model = self.model();
        if model.lost_network.is_some_and(|lost| sent <= lost) {
            return;
        }
        let Some(record) = model.machine(machine) else { return };
        if record.network != Network::There {
            self.set_network(&mut model, |record| match record.network {
                _ if record.machine.id == machine => Network::There,
                Network::Gone => Network::Back,
                other => other,
            });
        }
    }

    pub(crate) fn seen_now(&self) {
        let mut model = self.model();
        for record in &mut model.machines {
            if record.link() == MachineLink::Connected {
                record.seen = now();
            }
        }
    }

    /// The machine doesn't know this phone any more. Nothing of its conversations stays on the
    /// phone's disk, nor what still waited to go to it (Model::keeps).
    pub(crate) fn removed_there(&self, machine: &str) {
        self.update(|model| {
            // A pairing that broke off at the last step and never happened leaves nothing behind.
            if model.machine(machine).is_some_and(|record| record.unsure) {
                model.machines.retain(|record| record.machine.id != machine);
            } else if let Some(record) = model.machine(machine) {
                record.removed = true;
                record.sessions.clear();
                record.asks.clear();
            }
        });
        let _ = self.secrets.change_machines(|list| list.retain(|kept| kept.id != machine));
        {
            // Not while a save is under way, which could write one of them back.
            let _saving = lock(&self.saving);
            self.forget_files(machine, &[]);
        }
        // Now, and not with the next save: the system may end the app before that.
        self.save_outbox();
        account::tell(self);
    }

    // What machines say.

    pub(crate) fn welcomed(self: &Arc<Self>, machine: &str, welcome: Event) {
        let Event::Welcome {
            pairing,
            machine: mut info,
            mut sessions,
            mut asks,
            apps,
            removals,
            ..
        } = welcome
        else {
            return;
        };
        let shared = self.clone();
        self.handle.spawn(async move {
            // What was removed there, and what that computer still has to hear from here.
            // A fresh list says whether a computer that was removed has signed in again. Without
            // one it stays: the next look at the account brings its removal again, with a list.
            let has =
                |removal: &kr_wire::Removal| shared.model().machine(&removal.removed).is_some();
            let fresh = !removals.iter().any(has) || account::refresh(&shared).await.is_ok();
            for removal in &removals {
                if fresh || !has(removal) {
                    account::heed(&shared, removal, None).await;
                }
            }
            account::send(&shared);
        });
        info.name = plain_name(&info.name, "Computer");
        once(&mut sessions, |session| &session.id);
        once(&mut asks, |ask| &ask.id);
        for session in &mut sessions {
            session.size = drawable(session.size);
        }
        let live: Vec<String> = sessions.iter().map(|s| s.id.clone()).collect();
        let confirmed = self.model().machine(machine).is_some_and(|record| record.unsure);
        let updated =
            self.model().machine(machine).is_some_and(|r| r.machine.version != info.version);
        self.update(|model| {
            let Some(record) = model.machine(machine) else { return };
            // Asks that went while the phone was away.
            let gone: Vec<String> = record
                .asks
                .iter()
                .filter(|old| !asks.iter().any(|new| new.id == old.id))
                .map(|old| old.id.clone())
                .collect();
            for ask in gone {
                model.tell(|_| MachinesNews::AskOver {
                    machine: machine.to_owned(),
                    ask: ask.clone(),
                    over: AskOver::Gone,
                });
            }
            for session in &sessions {
                model.note_front(machine, session);
            }
            let Some(record) = model.machine(machine) else { return };
            let fronts: HashMap<String, u64> =
                record.sessions.iter().map(|s| (s.id.clone(), s.front)).collect();
            record.machine = Machine { id: machine.to_owned(), ..info.clone() };
            record.sessions = sessions.clone();
            record.asks = asks;
            record.apps = apps;
            record.pairing = pairing;
            record.unsure = false;
            record.removed = false;
            record.seen = now();
            for (machine, id) in model.talks.keys().filter(|key| key.0 == machine) {
                model.tell_unsent(machine, id);
            }
            for ((_, id), talk) in model.talks.iter_mut().filter(|(key, _)| key.0 == machine) {
                // Also where one connection took the place of another without a gap.
                talk.behind();
                match sessions.iter().find(|s| &s.id == id) {
                    Some(session) => {
                        talk.tell(|| TalkNews::Session(Box::new(session.clone())));
                        // What a full-screen program showed goes with it.
                        let same = session.kind == SessionKind::Screen
                            && fronts.get(id) == Some(&session.front);
                        if !same && talk.screen.take().is_some() {
                            talk.tell(|| TalkNews::Screen(None));
                        }
                    }
                    None => talk.tell(|| TalkNews::Ended),
                }
            }
        });
        self.update(|model| {
            let watched = model.watched(machine);
            model.outbox.0.retain(|out| {
                out.machine != machine
                    || out.failed.is_none()
                    || live.contains(&out.session)
                    // The person is looking at it.
                    || watched.contains(&out.session)
            });
        });
        {
            // Nor may a save that waits write back what goes now.
            let _saving = lock(&self.saving);
            lock(&self.changed_talks)
                .retain(|(of, session)| of != machine || live.contains(session));
            self.forget_files(machine, &live);
        }
        self.name_machine(machine, &info.name);
        if let Some(dark) = *lock(&self.dark) {
            self.send_quietly(machine, Call::Appearance { dark });
        }
        // A pairing whose last step got no answer turns out to have happened: it gets its pass.
        // An updated `kr` may have to hear the person's choice about notifications again.
        if confirmed {
            account::tell(self);
        }
        if confirmed || updated {
            push::retry(self);
        }
    }

    /// Keeps the machine's name where the notification extension finds it.
    pub(crate) fn name_machine(&self, machine: &str, name: &str) {
        let _ = self.secrets.change_machines(|list| {
            // A machine that was removed a moment ago stays removed.
            let pairing = self.model().machine(machine).map(|record| record.pairing.clone());
            let Some(pairing) = pairing else { return };
            match list.iter_mut().find(|kept| kept.id == machine) {
                Some(kept) => (kept.name, kept.pairing) = (name.to_owned(), pairing),
                None => list.push(KeptMachine {
                    id: machine.to_owned(),
                    name: name.to_owned(),
                    pairing,
                    seals: Vec::new(),
                }),
            }
        });
    }

    pub(crate) fn heard(&self, machine: &str, event: Event) {
        match event {
            Event::Machine { machine: mut info } => {
                info.name = plain_name(&info.name, "Computer");
                self.name_machine(machine, &info.name);
                self.update(|model| {
                    if let Some(record) = model.machine(machine) {
                        record.machine = Machine { id: machine.to_owned(), ..info };
                    }
                });
            }
            Event::Apps { apps } => self.update(|model| {
                if let Some(record) = model.machine(machine) {
                    record.apps = apps;
                }
            }),
            Event::Session { mut session } => self.update(|model| {
                session.size = drawable(session.size);
                model.note_front(machine, &session);
                let Some(record) = model.machine(machine) else { return };
                match record.session(&session.id) {
                    Some(old) => *old = session.clone(),
                    None => record.sessions.push(session.clone()),
                }
                model.tell_unsent(machine, &session.id);
                if let Some(talk) = model.talks.get_mut(&(machine.to_owned(), session.id.clone())) {
                    talk.tell(|| TalkNews::Session(Box::new(session.clone())));
                    if session.kind != SessionKind::Screen && talk.screen.take().is_some() {
                        talk.tell(|| TalkNews::Screen(None));
                    }
                }
            }),
            Event::Ended { session } => {
                self.update(|model| {
                    if !model.watched(machine).contains(&session) {
                        model.outbox.0.retain(|out| {
                            out.machine != machine || out.session != session || out.failed.is_none()
                        });
                    }
                    let Some(record) = model.machine(machine) else { return };
                    record.sessions.retain(|s| s.id != session);
                    let gone: Vec<String> = record
                        .asks
                        .iter()
                        .filter(|a| a.session == session)
                        .map(|a| a.id.clone())
                        .collect();
                    record.asks.retain(|a| a.session != session);
                    for ask in gone {
                        model.tell(|_| MachinesNews::AskOver {
                            machine: machine.to_owned(),
                            ask: ask.clone(),
                            over: AskOver::Gone,
                        });
                    }
                    let key = (machine.to_owned(), session.clone());
                    if let Some(talk) = model.talks.get_mut(&key) {
                        talk.tell(|| TalkNews::Ended);
                        if !talk.watched() {
                            model.talks.remove(&key);
                        }
                    }
                });
                // Nor may a save that waits write it back.
                let _saving = lock(&self.saving);
                lock(&self.changed_talks).remove(&(machine.to_owned(), session.clone()));
                self.folder.remove(&talk_file(machine, &session));
            }
            Event::Ask { ask } => self.update(|model| {
                if let Some(record) = model.machine(machine) {
                    match record.asks.iter_mut().find(|a| a.id == ask.id) {
                        Some(old) => *old = ask,
                        None => record.asks.push(ask),
                    }
                }
            }),
            Event::AskOver { ask, over } => self.update(|model| {
                model.tell(|_| MachinesNews::AskOver {
                    machine: machine.to_owned(),
                    ask: ask.clone(),
                    over: over.clone(),
                });
                if let Some(record) = model.machine(machine) {
                    record.asks.retain(|a| a.id != ask);
                }
            }),
            Event::Items { session, epoch, fresh, older, items } => {
                let key = (machine.to_owned(), session);
                let mut came = false;
                let mut model = self.model();
                if let Some(talk) = model.talks.get_mut(&key) {
                    let said = talk.take(epoch, fresh, older, items);
                    let mut gave_way = false;
                    for text in said {
                        gave_way |= model.outbox.came(&key.0, &key.1, &text);
                    }
                    if model.settle(&key.0, &key.1) || gave_way {
                        model.tell_sending(&key.0, &key.1);
                    }
                    came = gave_way;
                    lock(&self.changed_talks).insert(key);
                }
                drop(model);
                // What was sent is now in the conversation: both are written together, or an
                // app that is ended now would show it in neither.
                if came {
                    self.save_now();
                } else {
                    self.save_soon();
                }
            }
            Event::More { session, epoch, item, rev, after, text } => {
                let key = (machine.to_owned(), session);
                if let Some(talk) = self.model().talks.get_mut(&key)
                    && talk.epoch == epoch
                {
                    talk.take_more(&item, rev, after, &text);
                    lock(&self.changed_talks).insert(key);
                }
                self.save_soon();
            }
            Event::Screen { session, screen } => {
                if let Some(talk) = self.model().talks.get_mut(&(machine.to_owned(), session)) {
                    talk.screen = Some(screen.clone());
                    talk.tell(|| TalkNews::Screen(Some(screen.clone())));
                }
            }
            Event::Welcome { .. } | Event::Reply { .. } | Event::Unknown => {}
        }
    }

    pub(crate) fn replied(self: &Arc<Shared>, machine: &str, waiting: Waiting, got: Got) {
        match waiting.done {
            Done::Reply(answer) => {
                let _ = answer.send(Ok(got));
            }
            Done::Push { quiet } => match got {
                Got::Done => self.push.delivered(self, machine, quiet),
                _ => self.push.refused(machine),
            },
            Done::Say(said) => match got {
                Got::Done => self.taken(&said),
                Got::No { failure } if failure.why != Why::Unsure => self.failed(&said, failure),
                _ => self.gave_up(&said),
            },
            Done::Nothing => {}
        }
    }

    /// The machine has what was said. Its item usually takes its place; if none comes, it goes by
    /// itself. What was typed into a program that is shown as its screen makes none, and is there
    /// to be seen.
    fn taken(self: &Arc<Shared>, said: &str) {
        let mut model = self.model();
        let Some(out) = model.outbox.get(said) else { return };
        out.taken = true;
        let shown = out.shown;
        let (machine, session) = (out.machine.clone(), out.session.clone());
        let kind = model.machine(&machine).and_then(|r| r.session(&session)).map(|s| s.kind);
        if shown || kind == Some(SessionKind::Screen) {
            model.outbox.remove(said);
            model.tell_sending(&machine, &session);
        } else {
            let (shared, said) = (self.clone(), said.to_owned());
            self.handle.spawn(async move {
                sleep(ITEM).await;
                shared.drop_said(&said);
            });
        }
        drop(model);
        self.save_soon();
    }

    pub(crate) fn drop_held(&self, machine: &str, session: &str, front: u64) {
        let mut model = self.model();
        model.outbox.0.retain(|out| {
            let held = out.failed.as_ref().is_some_and(|failed| failed.why == Why::Held);
            !(held && out.machine == machine && out.session == session && out.front == front)
        });
        model.tell_sending(machine, session);
        drop(model);
        self.save_soon();
    }

    fn drop_said(&self, said: &str) {
        let mut model = self.model();
        let Some(out) = model.outbox.get(said) else { return };
        let (machine, session) = (out.machine.clone(), out.session.clone());
        model.outbox.remove(said);
        model.tell_sending(&machine, &session);
        drop(model);
        self.save_soon();
    }

    /// What was said didn't happen. The person sees why, and can send it again.
    pub(crate) fn failed(&self, said: &str, failure: Failure) {
        // The computer keeps one file waiting: only the latest can still be saved and opened.
        if failure.why == Why::Held {
            let mut model = self.model();
            let of = model.outbox.get(said).map(|out| (out.machine.clone(), out.session.clone()));
            for out in &mut model.outbox.0 {
                if of.as_ref() == Some(&(out.machine.clone(), out.session.clone()))
                    && let Some(older) = out.failed.as_mut().filter(|older| older.why == Why::Held)
                {
                    older.why = Why::NotNow;
                }
            }
        }
        self.change_said(said, |outbox| {
            if let Some(out) = outbox.get(said) {
                out.failed = Some(failure);
                out.shown = false;
            }
        });
    }

    /// Gives up on something that went out and got no reply.
    pub(crate) fn gave_up(&self, said: &str) {
        self.change_said(said, |outbox| outbox.doubt(said));
    }

    fn change_said(&self, said: &str, change: impl FnOnce(&mut Outbox)) {
        let mut model = self.model();
        let Some(out) = model.outbox.get(said) else { return };
        let (machine, session) = (out.machine.clone(), out.session.clone());
        change(&mut model.outbox);
        model.settle(&machine, &session);
        model.tell_sending(&machine, &session);
        drop(model);
        self.save_soon();
    }

    /// Something said is about to go out. Gives until when it may be sent again, or nothing if the
    /// person has taken it back, or sent it again with another key.
    pub(crate) fn going(&self, said: &str, key: &str) -> Option<u64> {
        let mut model = self.model();
        let goes = |out: &&mut Outgoing| out.key == key && out.failed.is_none() && !out.taken;
        let out = model.outbox.get(said).filter(goes)?;
        let first = out.sent.is_none();
        let sent = *out.sent.get_or_insert_with(now);
        drop(model);
        if first {
            // Written down before it goes, so that the limit holds also after a restart.
            self.save_outbox();
        }
        Some(sent + AGAIN.as_millis() as u64)
    }

    /// Sends something that nobody waits for.
    pub(crate) fn set_appearance(&self, dark: bool) {
        *lock(&self.dark) = Some(dark);
        let machines: Vec<String> = lock(&self.remotes).keys().cloned().collect();
        for machine in machines {
            self.send_quietly(&machine, Call::Appearance { dark });
        }
    }

    pub(crate) fn send_quietly(&self, machine: &str, call: Call) {
        let waiting = Waiting::within(call, Duration::from_secs(20), Done::Nothing);
        self.tell(machine, Tell::Call(waiting));
    }

    /// Gives something in the outbox to its machine's task. It waits there until it has arrived or
    /// the person takes it back.
    pub(crate) fn say(&self, model: &Model, said: &str) {
        let Some(out) = model.outbox.0.iter().find(|out| out.id == said) else { return };
        let call = Call::Say {
            session: out.session.clone(),
            front: out.front,
            text: out.as_saved(),
            files: out.files.iter().map(|f| f.file.path.clone()).collect(),
            when: out.when,
        };
        let until = out.sent.map(|sent| sent + AGAIN.as_millis() as u64);
        let done = Done::Say(said.to_owned());
        let (key, line) = (Some(out.key.clone()), (!out.agent).then(|| out.session.clone()));
        let waiting = Waiting { key, line, ..Waiting::new(call, until, done) };
        self.tell(&out.machine, Tell::Call(waiting));
    }

    /// Wi-Fi and mobile data changed places, or the phone woke. Each machine's task finds out
    /// whether its connection still works, and makes a new one beside it where it doesn't.
    pub(crate) async fn network_changed(&self) {
        self.net.changed().await;
        for remote in self.remotes() {
            let _ = remote.tell.send(Tell::Moved);
        }
    }

    // Conversations.

    /// The conversation of a session, read from disk the first time.
    pub(crate) fn talk<'a>(
        &self,
        model: &'a mut Model,
        machine: &str,
        session: &str,
    ) -> &'a mut Talk {
        let key = (machine.to_owned(), session.to_owned());
        model.talks.entry(key).or_insert_with(|| {
            self.folder
                .read(&talk_file(machine, session))
                .map(Talk::from_written)
                .unwrap_or_default()
        })
    }

    pub(crate) fn follow(&self, machine: &str, session: String) -> Call {
        let model = self.model();
        let talk = model.talks.get(&(machine.to_owned(), session.clone()));
        let epoch = talk.map(|t| t.epoch.clone()).unwrap_or_default();
        let after = talk.map_or(0, |t| t.rev);
        Call::Follow { session, epoch, after }
    }

    /// What to ask for again on a new connection.
    pub(crate) fn follows(&self, machine: &str) -> Vec<Call> {
        let watched: Vec<String> = self
            .model()
            .talks
            .iter_mut()
            .filter(|(key, _)| key.0 == machine)
            .filter_map(|(key, talk)| talk.watched().then(|| key.1.clone()))
            .collect();
        watched.into_iter().map(|session| self.follow(machine, session)).collect()
    }

    /// Removes what was written down for conversations of sessions that are over.
    fn forget_files(&self, machine: &str, live: &[String]) {
        let keep: HashSet<String> = live.iter().map(|s| talk_file(machine, s)).collect();
        let Ok(files) = std::fs::read_dir(self.folder.path(TALKS)) else { return };
        for name in files.filter_map(|f| f.ok()?.file_name().into_string().ok()) {
            let file = format!("{TALKS}/{name}");
            if name.starts_with(machine) && !keep.contains(&file) {
                self.folder.remove(&file);
            }
        }
    }
}

/// Each thing once: screens key their lists by these ids.
fn once<T>(list: &mut Vec<T>, id: impl Fn(&T) -> &String) {
    let mut had = HashSet::new();
    list.retain(|one| had.insert(id(one).clone()));
}

/// Writes the model down a moment after it changed.
async fn saver(shared: Arc<Shared>) {
    // A conversation that is still growing is written only every few seconds. What is missing
    // after a sudden end comes from the computer again.
    let mut talks_due = Instant::now();
    loop {
        let waiting = !lock(&shared.changed_talks).is_empty();
        tokio::select! {
            () = shared.save.notified() => sleep(Duration::from_millis(300)).await,
            () = sleep_until(talks_due), if waiting => {}
        }
        let talks = Instant::now() >= talks_due;
        // Also where nothing waits yet: something may come before it is written.
        if talks {
            talks_due = Instant::now() + TALKS_EVERY;
        }
        shared.save(talks);
    }
}
