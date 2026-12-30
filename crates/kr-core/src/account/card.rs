// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What the app shows of the account. Who can get into a computer is what that computer last told
//! the account.

use super::{GONE_ALREADY, Written, held, lock, sync};
use crate::shared::Shared;
use kr_net::{Listed, plain_name};

#[derive(Clone, Debug, Default, PartialEq, uniffi::Record)]
pub struct AccountCard {
    /// Nothing while signed out.
    pub email: Option<String>,
    /// The other phones and computers on the account, and the phones that can get into one of its
    /// computers without being on it.
    pub devices: Vec<AccountDevice>,
    /// The computers that a removed phone isn't cut off from yet.
    pub waiting: Vec<Waiting>,
    /// Signed in, and the account's list hasn't come yet: no device in it says nothing.
    #[uniffi(default = false)]
    pub looking: bool,
    /// Another phone, by this name, let this one in, and nobody has tapped Done here yet. Say
    /// that, with Done and "That wasn't me": see `confirm_let_in`.
    #[uniffi(default = None)]
    pub let_in: Option<String>,
    /// "That wasn't me" was tapped, and the account hasn't heard of it yet. It is tried again by
    /// itself.
    #[uniffi(default = false)]
    pub signing_out: bool,
    /// What the person has to know, signed in or not. Show it until they put it away: see
    /// `dismiss_warning`.
    #[uniffi(default = None)]
    pub warning: Option<String>,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct AccountDevice {
    pub id: String,
    pub name: String,
    pub computer: bool,
    /// Signed in on the account. Not so for a phone that only a computer says it lets in.
    pub signed_in: bool,
    /// Added here already: a computer that this phone has, or a phone that it let in.
    pub here: bool,
    /// It joined the account after this phone did. The older of two phones lets the newer one in.
    pub newer: bool,
    /// The computers that a phone can get into, by name.
    pub gets_into: Vec<String>,
    /// A new phone that can't be let in for a few minutes: a wrong number was tapped.
    #[uniffi(default = false)]
    pub held_back: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, uniffi::Record)]
pub struct Waiting {
    pub phone: String,
    pub computer: String,
    pub how: HowCut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, uniffi::Enum)]
pub enum HowCut {
    /// The computer is being told.
    Coming,
    /// It is off, and hears of it when it is on.
    Off,
    /// Nothing that this phone can do reaches it: kr remove has to be typed there.
    ByHand,
    /// The computer keeps it: it was paired there again, or the computer didn't take the
    /// removal. Said until it goes there, or the person hides the line: see `hide_waiting`.
    Again,
}

pub(super) fn card(shared: &Shared) -> AccountCard {
    let written = lock(&shared.account.written).clone();
    let waiting = waiting(shared, &written);
    let warning = written.unsure.as_deref().map(|email| match email {
        "" => GONE_ALREADY.to_owned(),
        email => format!(
            "This phone had already been signed out of {email}, so others may still be signed in \
             there. Change your email password, then sign in and delete the account."
        ),
    });
    let Some(signed) = shared.account.signed() else {
        return AccountCard { waiting, warning, ..AccountCard::default() };
    };
    // Somebody else is in the account, so nothing in it is offered while the server is being told.
    if written.unwanted {
        let email = Some(signed.at.email);
        return AccountCard {
            email,
            waiting,
            warning,
            signing_out: true,
            ..AccountCard::default()
        };
    }
    let me = shared.net.key().public().to_string();
    let joined = written.devices.iter().find(|device| device.key == me).map(|device| device.added);
    let model = shared.model();
    let mut devices: Vec<AccountDevice> = written
        .devices
        .iter()
        .filter(|device| device.key != me)
        .map(|device| {
            let computer = device.kind == "machine";
            let here = if computer {
                let found = model.machines.iter().find(|record| record.machine.id == device.key);
                // One that hasn't said yet that it has this phone isn't added yet: a comparison
                // is written down before it ends.
                found.is_some_and(|record| !record.removed && !record.unsure)
            } else {
                written.mine.iter().any(|phone| phone.key == device.key)
            };
            let name = plain_name(&device.name, if computer { "Computer" } else { "Phone" });
            let newer = joined.is_some_and(|joined| device.added > joined);
            let gets_into = gets_into(&written, &device.key);
            let id = device.key.clone();
            let held_back = !computer && newer && !here && held(&written);
            AccountDevice { id, name, computer, signed_in: true, here, newer, gets_into, held_back }
        })
        .collect();
    // A list that has come names at least this phone.
    let looking = written.devices.is_empty();
    // Phones that a computer lets in and that aren't on the account can be removed too.
    for listed in written.devices.iter().filter_map(|device| device.phones.as_ref()).flatten() {
        let key = &listed.phone;
        if *key == me || devices.iter().any(|device| device.id == *key) {
            continue;
        }
        let gets_into = gets_into(&written, key);
        if gets_into.is_empty() {
            continue;
        }
        devices.push(AccountDevice {
            id: key.clone(),
            name: plain_name(&listed.name, "Phone"),
            computer: false,
            signed_in: false,
            here: written.mine.iter().any(|phone| phone.key == *key),
            newer: false,
            gets_into,
            held_back: false,
        });
    }
    let let_in = written.let_in.map(|let_in| let_in.name);
    AccountCard {
        email: Some(signed.at.email),
        devices,
        waiting,
        looking,
        let_in,
        signing_out: false,
        warning,
    }
}

/// The computers that say they let this phone in, less those that have yet to hear that it was
/// removed: the line about waiting says that.
fn gets_into(written: &Written, phone: &str) -> Vec<String> {
    let waits = |computer: &Listed| {
        written.removals.iter().any(|sent| {
            sent.removal.removed == phone
                && sent.waiting.contains(&computer.key)
                && sync::still_in(computer, &sent.removal)
        })
    };
    let computers = written.devices.iter().filter(|computer| {
        let lists = computer.phones.iter().flatten().any(|listed| listed.phone == phone);
        lists && !waits(computer)
    });
    computers.map(name_of).collect()
}

fn name_of(computer: &Listed) -> String {
    plain_name(&computer.name, "Computer")
}

fn waiting(shared: &Shared, written: &Written) -> Vec<Waiting> {
    let off = lock(&shared.account.off).clone();
    let model = shared.model();
    let mut waiting = Vec::new();
    for sent in &written.removals {
        // Only a removed phone has computers to hear of it, so one without a name is a removal
        // that an earlier app kept. That case goes once no such app is installed.
        let phone = sent.phone.as_deref().unwrap_or("A phone");
        for computer in &sent.waiting {
            let listed = written.devices.iter().find(|device| device.key == *computer);
            let record = model.machines.iter().find(|r| r.machine.id == *computer && !r.removed);
            // What it says counts. One that doesn't say hears it from this phone, if this phone
            // is in it.
            let told = listed.filter(|listed| listed.phones.is_some());
            if told.is_some_and(|told| !sync::still_in(told, &sent.removal)) {
                continue;
            }
            let how = match (told.is_some() || record.is_some(), off.contains(computer)) {
                (false, _) => HowCut::ByHand,
                (true, true) => HowCut::Off,
                (true, false) => HowCut::Coming,
            };
            if sent.quiet && how == HowCut::ByHand {
                continue;
            }
            let name = match (record, sent.computers.get(computer)) {
                (Some(_), _) | (None, None) => model.name_of(computer),
                (None, Some(name)) => name.clone(),
            };
            waiting.push(Waiting { phone: phone.to_owned(), computer: name, how });
        }
    }
    waiting.extend(written.kept.iter().map(|kept| {
        let (phone, computer) = (kept.phone.clone(), kept.name.clone());
        Waiting { phone, computer, how: HowCut::Again }
    }));
    waiting.sort();
    waiting.dedup();
    waiting
}
