// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Keeps this phone in step with the account: removals both ways, the grants that it signs, and
//! the computers that another phone signed it into.

use super::{OwnPhone, Sent, Signed, change, forget_sign_in, lock, put_removed, server, trouble};
use crate::model::{Record, now};
use crate::push;
use crate::shared::Shared;
use crate::trouble::Trouble;
use kr_net::iroh::{Endpoint, EndpointId};
use kr_net::{
    AccountError, Accounts, CLOCKS, Listed, address, grant_is_sound, plain_name, removal_is_signed,
    show_grant, sign_grant, sign_removal,
};
use kr_wire::{Call, Got, Grant, JOIN_ALPN, Millis, Removal};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{sleep, timeout};

/// Grants are signed again after this, so that they die a month after their signer stops meaning
/// them.
const RENEW: Millis = 7 * 24 * 60 * 60_000;
/// How often the app looks while it is in front.
const AGAIN: Duration = Duration::from_secs(15);
/// For each step of reaching a computer.
const STEP: Duration = Duration::from_secs(10);

/// Goes on for as long as the core does.
pub(crate) async fn keep_fresh(shared: Arc<Shared>) {
    let mut active = shared.active.subscribe();
    loop {
        if !*active.borrow_and_update() {
            if active.changed().await.is_err() {
                return;
            }
            continue;
        }
        let _ = refresh(&shared).await;
        deliver(&shared).await;
        tokio::select! {
            () = sleep(AGAIN) => {}
            changed = active.changed() => if changed.is_err() { return },
        }
    }
}

/// Brings this phone up to date with the account.
pub(super) async fn refresh(shared: &Arc<Shared>) -> Result<(), Trouble> {
    let _one = shared.account.one.lock().await;
    let Some(signed) = shared.account.signed() else { return Ok(()) };
    let (endpoint, server) = server(shared).await?;
    let name = plain_name(&shared.setup.phone, "Phone");
    let listing = match server.list(shared.net.key(), &signed.at, &name).await {
        Ok(listing) => listing,
        Err(AccountError::SignedOut) => {
            // Not if the person signed in again while this was on its way.
            if shared.account.signed().is_some_and(|now| now.at.token == signed.at.token) {
                forget_sign_in(shared, true);
            }
            return Ok(());
        }
        Err(error) => return Err(trouble(error)),
    };
    if listing.account != signed.at.account {
        return Ok(());
    }
    // One spelling for each key, so that a removal names a device as the list does.
    let devices: Vec<Listed> = listing
        .devices
        .into_iter()
        .filter_map(|mut device| {
            device.key = device.key.parse::<EndpointId>().ok()?.to_string();
            Some(device)
        })
        .collect();
    // Before the list is replaced, which is what still says that a removed device was a computer.
    let mut news = false;
    for removal in &listing.removals {
        news |= heed(shared, removal).await;
    }
    change(shared, |written| written.devices = devices);
    if news {
        // Not waited for: a computer may be off.
        let there = shared.clone();
        shared.handle.spawn(async move { deliver(&there).await });
    }
    take(shared, &endpoint, &listing.grants).await;
    give(shared, &server, &signed).await;
    Ok(())
}

/// The computers that this phone has, except `not`.
fn paired(shared: &Shared, not: &str) -> Vec<String> {
    let model = shared.model();
    let paired = model.machines.iter().filter(|r| !r.removed && r.machine.id != not);
    paired.map(|record| record.machine.id.clone()).collect()
}

/// A removal that one of this phone's own phones signed, or this phone itself: forget what it
/// names, and keep it for the computers. True if it was news.
pub(crate) async fn heed(shared: &Arc<Shared>, removal: &Removal) -> bool {
    let Some(signed) = shared.account.signed() else { return false };
    let me = shared.net.key().public().to_string();
    // One that names this phone is from before this sign-in: our server signs out a device that
    // is taken off.
    if removal.account != signed.at.account || removal.removed == me || !removal_is_signed(removal)
    {
        return false;
    }
    let computer = {
        let written = lock(&shared.account.written);
        // Its own, too: the answer to a Remove can get lost.
        let trusted =
            removal.signer == me || written.mine.iter().any(|phone| phone.key == removal.signer);
        // Whoever passes one on signs it again, so the signer doesn't tell two apart.
        let done = written.removals.iter().any(|sent| {
            sent.removal.removed == removal.removed && sent.removal.made == removal.made
        });
        // The person compared digits with it since: this was about the time before. Nothing that
        // our server says can do that.
        let back = written
            .mine
            .iter()
            .any(|phone| phone.key == removal.removed && phone.compared > removal.made + CLOCKS);
        if !trusted || done || back {
            return false;
        }
        let listed =
            written.devices.iter().any(|d| d.key == removal.removed && d.kind == "machine");
        listed || shared.model().machine(&removal.removed).is_some()
    };
    let waiting = if computer { Vec::new() } else { paired(shared, &removal.removed) };
    change(shared, |written| {
        written.mine.retain(|phone| phone.key != removal.removed);
        put_removed(written, &removal.removed);
        written.removals.push(Sent { removal: removal.clone(), waiting });
    });
    if shared.remote(&removal.removed).is_ok() {
        let _ = shared.remove_machine(&removal.removed);
        push::forget(shared, &removal.removed).await;
    }
    true
}

/// Takes a device off the account, and off this phone and the computers.
pub(super) async fn remove(shared: &Arc<Shared>, device: &str) -> Result<(), Trouble> {
    let signed = super::signed(shared)?;
    let removal = Removal {
        account: signed.at.account.clone(),
        removed: device.to_owned(),
        made: now(),
        signer: String::new(),
        sig: String::new(),
    };
    let removal = sign_removal(shared.net.key(), removal)
        .ok_or_else(|| Trouble::here("That can't be removed."))?;
    let (_endpoint, server) = server(shared).await?;
    server.remove(shared.net.key(), &signed.at, &removal).await.map_err(trouble)?;
    let computer = lock(&shared.account.written)
        .devices
        .iter()
        .any(|listed| listed.key == device && listed.kind == "machine");
    // Every computer that this phone is in has to hear that a phone is gone.
    let waiting = if computer { Vec::new() } else { paired(shared, device) };
    change(shared, |written| {
        written.mine.retain(|phone| phone.key != device);
        written.devices.retain(|listed| listed.key != device);
        put_removed(written, device);
        written.removals.push(Sent { removal, waiting });
    });
    if computer && shared.remote(device).is_ok() {
        let _ = shared.remove_machine(device);
        push::forget(shared, device).await;
    }
    let shared = shared.clone();
    shared.handle.clone().spawn(async move { deliver(&shared).await });
    Ok(())
}

/// Sends the computers the removals that they haven't confirmed.
pub(crate) async fn deliver(shared: &Arc<Shared>) {
    let waiting: Vec<(String, Removal)> = lock(&shared.account.written)
        .removals
        .iter()
        .flat_map(|sent| sent.waiting.iter().map(|m| (m.clone(), sent.removal.clone())))
        .collect();
    for (machine, removal) in waiting {
        // Signed with this phone's key: a computer may not know the phone that signed first.
        let Some(sent) = sign_removal(shared.net.key(), removal.clone()) else { continue };
        let call = Call::Forget { removal: Box::new(sent) };
        // A computer that was removed here has nothing to hear.
        let heard = shared.remote(&machine).is_err()
            || matches!(shared.call(&machine, call, STEP).await, Ok(Got::Done));
        if heard {
            change(shared, |written| {
                for sent in &mut written.removals {
                    if sent.removal == removal {
                        sent.waiting.retain(|waits| *waits != machine);
                    }
                }
            });
        }
    }
}

/// The computers that this phone is in and that are on the account: id, pairing and name.
fn computers(shared: &Shared) -> Vec<(String, String, String)> {
    let listed: Vec<String> = lock(&shared.account.written)
        .devices
        .iter()
        .filter(|device| device.kind == "machine")
        .map(|device| device.key.clone())
        .collect();
    let model = shared.model();
    let sure = model.machines.iter().filter(|r| !r.removed && !r.unsure && !r.pairing.is_empty());
    sure.filter(|record| listed.contains(&record.machine.id))
        .map(|r| {
            let name = plain_name(&r.machine.name, "Computer");
            (r.machine.id.clone(), r.pairing.clone(), name)
        })
        .collect()
}

/// What this phone signs so that `phone` gets into the computers that it is in.
pub(super) fn grants_for(shared: &Shared, phone: &str, name: &str) -> Vec<Grant> {
    let Some(signed) = shared.account.signed() else { return Vec::new() };
    computers(shared)
        .into_iter()
        .filter_map(|(computer, pairing, computer_name)| {
            let grant = Grant {
                account: signed.at.account.clone(),
                phone: phone.to_owned(),
                computer,
                pairing,
                made: now(),
                phone_name: plain_name(name, "Phone"),
                computer_name,
                signer: String::new(),
                sig: String::new(),
            };
            sign_grant(shared.net.key(), grant)
        })
        .collect()
}

/// Leaves the grants for this phone's other phones on our server, for those that are off.
async fn give(shared: &Shared, server: &Accounts, signed: &Signed) {
    let (phones, given) = {
        let written = lock(&shared.account.written);
        // With when each joined: one that signed in again gets its grants again.
        let joined =
            |key: &str| written.devices.iter().find(|device| device.key == key).map(|d| d.added);
        let phones: Vec<(OwnPhone, Millis)> = written
            .mine
            .iter()
            .filter_map(|phone| Some((phone.clone(), joined(&phone.key)?)))
            .collect();
        (phones, written.given.clone())
    };
    let keys: Vec<(&str, Millis)> =
        phones.iter().map(|(phone, joined)| (phone.key.as_str(), *joined)).collect();
    let digest = format!("{keys:?} {:?}", computers(shared));
    if given.is_some_and(|(what, at)| what == digest && now().saturating_sub(at) < RENEW) {
        return;
    }
    let grants: Vec<Grant> =
        phones.iter().flat_map(|(phone, _)| grants_for(shared, &phone.key, &phone.name)).collect();
    if server.put_grants(shared.net.key(), &signed.at, &grants).await.is_ok() {
        change(shared, |written| written.given = Some((digest, now())));
    }
}

/// Goes to the computers that a phone of this one's signed it into, and shows them the grant.
pub(super) async fn take(shared: &Arc<Shared>, endpoint: &Endpoint, grants: &[Grant]) {
    let Some(signed) = shared.account.signed() else { return };
    let me = shared.net.key().public().to_string();
    let mut wanted: Vec<&Grant> = Vec::new();
    {
        let written = lock(&shared.account.written);
        let model = shared.model();
        for grant in grants {
            let fits = grant.account == signed.at.account
                && grant.phone == me
                && written.mine.iter().any(|phone| phone.key == grant.signer)
                && !written.removed.contains(&grant.computer)
                && grant_is_sound(grant, now())
                // A computer that this phone has, or that removed it, is left as it is.
                && !model.machines.iter().any(|r| r.machine.id == grant.computer);
            if fits {
                wanted.push(grant);
            }
        }
    }
    // A computer may turn one approval down and take another, so each is tried until one works.
    for grant in wanted {
        if shared.model().machine(&grant.computer).is_none() {
            show(shared, endpoint, grant).await;
        }
    }
}

async fn show(shared: &Arc<Shared>, endpoint: &Endpoint, grant: &Grant) -> Option<()> {
    let computer: EndpointId = grant.computer.parse().ok()?;
    let connection = timeout(STEP, endpoint.connect(address(computer), JOIN_ALPN)).await;
    let connection = connection.ok()?.ok()?;
    let answer = timeout(STEP * 2, show_grant(&connection, grant.clone())).await;
    connection.close(0u32.into(), b"");
    let (pairing, name) = answer.ok()?.ok()?;
    let id = grant.computer.clone();
    let record = Record::new(id.clone(), name.clone(), pairing);
    shared.update(|model| {
        if model.machine(&id).is_none() {
            model.machines.push(record);
        }
    });
    shared.not_leaving(&id);
    shared.name_machine(&id, &name);
    shared.start_remote(&id);
    super::tell(shared);
    push::retry(shared);
    Some(())
}
