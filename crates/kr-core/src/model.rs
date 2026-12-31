// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What the core knows. The part about machines is also written down, so that the first screen is
//! there at once at the next start.

use crate::machines::{MachineCard, MachineLink, MachinesNews};
use crate::mailbox::Mailbox;
use crate::outbox::{Outbox, at_prompt};
use crate::palette::Order;
use crate::session::Sending;
use crate::talk::{Talk, TalkNews};
use kr_wire::{Ask, InstalledApp, Machine, Os, Session, SessionState};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Weak;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::time::Instant;

pub(crate) fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Record {
    pub machine: Machine,
    /// The id of this phone's pairing with it.
    pub pairing: String,
    /// The pairing broke off at the last step: the machine may or may not have kept this phone.
    #[serde(default)]
    pub unsure: bool,
    #[serde(default)]
    pub removed: bool,
    /// When it was last connected.
    #[serde(default)]
    pub seen: u64,
    #[serde(default)]
    pub sessions: Vec<Session>,
    #[serde(default)]
    pub asks: Vec<Ask>,
    #[serde(default)]
    pub apps: Vec<InstalledApp>,
    /// What the connection came to. Phones see [`Record::link`].
    #[serde(skip)]
    pub link: Option<MachineLink>,
    #[serde(skip)]
    pub network: Network,
}

/// This phone's own network, as far as one machine is concerned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Network {
    #[default]
    There,
    /// The phone's system says that there is none.
    Gone,
    /// There is one again. Whether the connection has outlived that is still to be seen.
    Back,
}

impl Record {
    /// A machine that was just paired and hasn't said anything yet.
    pub(crate) fn new(id: String, name: String, pairing: String) -> Record {
        let machine = Machine {
            id,
            name,
            os: Os::Other,
            system: String::new(),
            version: String::new(),
            home: String::new(),
            can_show_windows: false,
            updating: false,
            settings: Default::default(),
        };
        Record {
            machine,
            pairing,
            unsure: false,
            removed: false,
            seen: now(),
            sessions: Vec::new(),
            asks: Vec::new(),
            apps: Vec::new(),
            link: None,
            network: Network::There,
        }
    }

    /// What the connection came to. Says whether that is anything new.
    pub(crate) fn came_to(&mut self, link: MachineLink) -> bool {
        // A try that came to nothing says more than that the network is back, also if it ends as the
        // last one did.
        let tried = self.network == Network::Back && link != MachineLink::Connected;
        if tried {
            self.network = Network::There;
        }
        let new = self.link.as_ref() != Some(&link);
        self.link = Some(link);
        new || tried
    }

    pub(crate) fn link(&self) -> MachineLink {
        let since = self.seen;
        let link = self.link.clone().unwrap_or(MachineLink::Connecting { since });
        match (self.network, link) {
            _ if self.removed => MachineLink::Removed,
            (_, link @ (MachineLink::Removed | MachineLink::UpdateApp)) => link,
            (Network::Gone, _) => MachineLink::Offline { since },
            // A connection that ends once the network is back was dead since before that.
            (Network::Back, _) | (_, MachineLink::Connecting { .. }) => {
                MachineLink::Connecting { since }
            }
            (Network::There, link) => link,
        }
    }

    pub(crate) fn session(&mut self, id: &str) -> Option<&mut Session> {
        self.sessions.iter_mut().find(|session| session.id == id)
    }

    fn card(&self) -> MachineCard {
        let mut sessions = self.sessions.clone();
        sessions.sort_by_key(|session| {
            let rank = match session.state {
                _ if session.password.is_some() => 0,
                SessionState::NeedsYou { .. } => 0,
                SessionState::Working { .. } => 1,
                SessionState::Finished { .. } => 2,
                SessionState::Idle | SessionState::Unknown => 3,
            };
            (rank, std::cmp::Reverse(session.active))
        });
        let mut asks = self.asks.clone();
        asks.sort_by_key(|ask| std::cmp::Reverse(ask.since));
        MachineCard {
            machine: self.machine.clone(),
            link: self.link(),
            sessions,
            asks,
            apps: self.apps.clone(),
            unsent: Vec::new(),
        }
    }
}

/// The id of the button that starts an app: an alias has the same id at a prompt.
pub(crate) fn button_of(app: &str) -> String {
    match app.starts_with("alias/") {
        true => app.to_owned(),
        false => format!("start/{app}"),
    }
}

/// A machine's name as it is shown. Two machines with one name are told apart, so that neither
/// passes for the other. `all` are the ids and names of the machines.
pub(crate) fn told_apart<'a>(
    id: &str,
    name: &str,
    mut all: impl Iterator<Item = (&'a str, &'a str)>,
) -> String {
    // Spaces and characters that don't show make no difference to the eye.
    let seen = |name: &str| {
        let shown = name.chars().filter(|c| !c.is_whitespace() && !kr_net::hides(*c));
        shown.collect::<String>().to_lowercase()
    };
    let own = seen(name);
    if all.any(|(other, theirs)| other != id && seen(theirs) == own) {
        format!("{name} ({})", id.get(..4).unwrap_or(id))
    } else {
        name.to_owned()
    }
}

#[derive(Default)]
pub(crate) struct Model {
    pub machines: Vec<Record>,
    pub talks: HashMap<(String, String), Talk>,
    pub order: Order,
    pub outbox: Outbox,
    /// The number that a session had before the one now, and whether that was its shell's prompt.
    before: HashMap<String, (u64, bool)>,
    watchers: Vec<Weak<Mailbox<MachinesNews>>>,
    /// This phone's system says that there is no network.
    pub offline: bool,
    /// When it last began to say so.
    pub lost_network: Option<Instant>,
}

impl Model {
    /// As it was written down at the last start.
    pub(crate) fn new(machines: Vec<Record>, order: Order, outbox: Outbox) -> Model {
        Model { machines, order, outbox, ..Model::default() }
    }

    /// Whether what was said to or by this computer is written down: it is one of this phone's, and
    /// hasn't removed it. A screen that still shows one goes on to, from memory.
    pub(crate) fn keeps(&self, machine: &str) -> bool {
        self.machines.iter().any(|record| record.machine.id == machine && !record.removed)
    }

    /// What was said and is to be written down.
    pub(crate) fn kept_outbox(&self) -> Outbox {
        let kept = self.outbox.0.iter().filter(|out| self.keeps(&out.machine));
        Outbox(kept.cloned().collect())
    }

    /// The sessions of a machine whose conversations are on screen.
    pub(crate) fn watched(&mut self, machine: &str) -> Vec<String> {
        let talks = self.talks.iter_mut().filter(|(key, _)| key.0 == machine);
        talks.filter_map(|(key, talk)| talk.watched().then(|| key.1.clone())).collect()
    }

    /// What of a conversation is still on its way.
    pub(crate) fn sending(&self, machine: &str, session: &str) -> Vec<Sending> {
        let record = self.machines.iter().find(|record| record.machine.id == machine);
        let connected =
            record.is_some_and(|record| matches!(record.link, Some(MachineLink::Connected)));
        let now = record.and_then(|record| record.sessions.iter().find(|s| s.id == session));
        self.outbox.sending(machine, session, connected, now)
    }

    /// Gives what has failed its place among the items. Not before those have come that this phone
    /// missed, or it would stand above what the person hasn't seen.
    pub(crate) fn settle(&mut self, machine: &str, session: &str) -> bool {
        let talk = self.talks.get_mut(&(machine.to_owned(), session.to_owned()));
        let Some(last) = talk.and_then(Talk::last) else { return false };
        self.outbox.settle(machine, session, last)
    }

    /// Tells the screens of a conversation what of it is still on its way.
    pub(crate) fn tell_sending(&self, machine: &str, session: &str) {
        if let Some(talk) = self.talks.get(&(machine.to_owned(), session.to_owned())) {
            let sending = self.sending(machine, session);
            talk.tell(|| TalkNews::Sending(sending.clone()));
        }
    }

    /// Notes what was in front, before news of the session takes its place.
    pub(crate) fn note_front(&mut self, machine: &str, new: &Session) {
        let old = self.machine(machine).and_then(|record| record.session(&new.id));
        if let Some(old) = old.filter(|old| old.front != new.front) {
            let was = (old.front, at_prompt(old));
            self.before.insert(new.id.clone(), was);
        }
    }

    /// Whether that number is or was the shell's prompt, as far back as this phone knows.
    pub(crate) fn was_prompt(&mut self, machine: &str, session: &str, front: u64) -> bool {
        let now = self.machine(machine).and_then(|record| record.session(session));
        match now.filter(|now| now.front == front) {
            Some(now) => at_prompt(now),
            None => self.before.get(session).is_some_and(|was| *was == (front, true)),
        }
    }

    /// Before a screen hears that another program is in front: what wasn't sent may no longer be
    /// sent again then, and its button must be gone first.
    pub(crate) fn tell_unsent(&self, machine: &str, session: &str) {
        let mut unsent = self.outbox.0.iter().filter(|out| out.failed.is_some());
        if unsent.any(|out| out.machine == machine && out.session == session) {
            self.tell_sending(machine, session);
        }
    }

    pub(crate) fn machine(&mut self, id: &str) -> Option<&mut Record> {
        self.machines.iter_mut().find(|record| record.machine.id == id)
    }

    pub(crate) fn name_of(&self, id: &str) -> String {
        let found = self.machines.iter().find(|record| record.machine.id == id);
        found.map_or_else(|| "the computer".into(), |record| self.shown_name(record))
    }

    fn shown_name(&self, record: &Record) -> String {
        let all = self.machines.iter().map(|r| (r.machine.id.as_str(), r.machine.name.as_str()));
        told_apart(&record.machine.id, &record.machine.name, all)
    }

    pub(crate) fn cards(&self) -> Vec<MachineCard> {
        let card = |record: &Record| {
            let mut card = record.card();
            card.machine.name = self.shown_name(record);
            // What was started most comes first; the machine's own order stays among equals.
            card.apps.sort_by_key(|app| std::cmp::Reverse(self.order.count(&button_of(&app.id))));
            let here = self.outbox.0.iter().filter(|out| out.machine == card.machine.id);
            // What went out has probably arrived, and arrives by itself if it hasn't.
            let unsent = here.filter(|out| out.failed.is_some() || out.sent.is_none());
            card.unsent = unsent.map(|out| out.session.clone()).collect();
            card
        };
        self.machines.iter().map(card).collect()
    }

    pub(crate) fn watch(&mut self, watcher: Weak<Mailbox<MachinesNews>>) {
        if let Some(watcher) = watcher.upgrade() {
            watcher.post(MachinesNews::List(self.cards()));
        }
        self.watchers.push(watcher);
    }

    /// Tells every screen that shows machines.
    pub(crate) fn tell(&mut self, news: impl Fn(&Model) -> MachinesNews) {
        self.watchers.retain(|watcher| watcher.strong_count() > 0);
        for watcher in self.watchers.iter().filter_map(Weak::upgrade) {
            watcher.post(news(self));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MachineLink, Network, Record, told_apart};

    #[test]
    fn a_computer_that_is_off_is_away_again_once_a_try_failed_on_the_new_network() {
        let mut record = Record::new("aaaa1111".into(), "Studio Mac".into(), String::new());
        let away = MachineLink::Away { since: record.seen };
        assert!(record.came_to(away.clone()));
        assert!(!record.came_to(away.clone()));
        record.network = Network::Back;
        assert_eq!(record.link(), MachineLink::Connecting { since: record.seen });
        assert!(record.came_to(away.clone()));
        assert_eq!(record.link(), away);
        // A connection from before the loss ends only now, and wasn't there any more all that time.
        record.came_to(MachineLink::Connected);
        record.network = Network::Back;
        record.came_to(MachineLink::Connecting { since: record.seen + 12_000 });
        assert_eq!(record.link(), MachineLink::Connecting { since: record.seen });
    }

    #[test]
    fn only_a_name_that_two_machines_have_is_marked() {
        let all = [("aaaa1111", "Studio Mac"), ("bbbb2222", "studio mac"), ("cccc3333", "Server")];
        let shown = |id: &str, name: &str| told_apart(id, name, all.into_iter());
        assert_eq!(shown("aaaa1111", "Studio Mac"), "Studio Mac (aaaa)");
        assert_eq!(shown("bbbb2222", "studio mac"), "studio mac (bbbb)");
        assert_eq!(shown("cccc3333", "Server"), "Server");
        let padded = [("aaaa1111", "Studio Mac"), ("dddd4444", "Studio  Mac\u{200b} ")];
        let shown = told_apart("aaaa1111", "Studio Mac", padded.into_iter());
        assert_eq!(shown, "Studio Mac (aaaa)");
    }
}
