// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Keeps this phone in step with the account: removals both ways, the grants that it signs, and
//! the computers that another phone signed it into.

use super::{
    Kept, OwnPhone, Sent, Signed, Written, change, forget_sign_in, keep, let_back_in, lock,
    put_removed, server, signed_while_out, tell, trouble,
};
use crate::model::{Record, now};
use crate::push;
use crate::shared::Shared;
use crate::trouble::Trouble;
use kr_net::iroh::EndpointId;
use kr_net::{
    AccountError, Accounts, CanGetIn, Listed, address, ask_to_look, grant_is_sound, plain_name,
    removal_is_sound, show_grant, sign_grant, sign_removal,
};
use kr_wire::{Call, Door, Got, Grant, JOIN_ALPN, Millis, Removal, Why};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};

/// Grants are signed again after this, so that they die a month after their signer stops meaning
/// them.
const RENEW: Millis = 7 * 24 * 60 * 60_000;
/// How often the app looks while it is in front.
const AGAIN: Duration = Duration::from_secs(15);
/// For each step of reaching a computer.
const STEP: Duration = Duration::from_secs(10);
/// Removals by other people's phones that are remembered as taken into account.
const MOST_DROPPED: usize = 200;
/// The most lines about computers that keep a phone. Removals are rare.
const MOST_KEPT: usize = 200;
/// A computer reports its latest phones only, up to this many: one that isn't among as many may
/// still be in.
const MOST_REPORTED: usize = 100;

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
        if shared.account.unkept.load(Ordering::Relaxed) {
            keep(&shared, |_| {});
        }
        let _ = refresh(&shared).await;
        deliver(&shared).await;
        tokio::select! {
            () = sleep(AGAIN) => {}
            changed = active.changed() => if changed.is_err() { return },
        }
    }
}

/// Takes the list that our server gave, less what it has yet to hear was removed. One spelling
/// for each key, so that a removal names a device as the list does.
fn keep_list(written: &mut Written, account: &str, devices: Vec<Listed>) {
    let spelled = devices.into_iter().filter_map(|mut device| {
        device.key = device.key.parse::<EndpointId>().ok()?.to_string();
        Some(device)
    });
    let gone = |key: &str| {
        written.removals.iter().any(|sent| {
            sent.unsaid && sent.removal.account == account && sent.removal.removed == key
        })
    };
    written.devices = spelled.filter(|device| !gone(&device.key)).collect();
}

/// Tells our server of the removals that it hasn't heard of. True if it took one.
async fn say(shared: &Arc<Shared>, server: &Accounts, signed: &Signed) -> bool {
    let unsaid: Vec<(Removal, BTreeMap<String, String>, bool)> = lock(&shared.account.written)
        .removals
        .iter()
        .filter(|sent| sent.unsaid && sent.removal.account == signed.at.account)
        .map(|sent| {
            let computer = sent.phone.is_none() || sent.quiet;
            (sent.removal.clone(), sent.computers.clone(), computer)
        })
        .collect();
    let mut took = false;
    for (removal, computers, computer) in unsaid {
        // Our server hears only of the pairings on computers that are on the account.
        let mut said = removal.clone();
        if let Some(by) = &mut said.by {
            by.retain(|door| computers.contains_key(&door.computer));
        }
        match server.remove(shared.net.key(), &signed.at, &said).await {
            Ok(()) => took = true,
            Err(AccountError::Unreachable) => break,
            Err(_) => continue,
        }
        change(shared, |written| {
            for sent in written.removals.iter_mut().filter(|sent| sent.removal == removal) {
                sent.unsaid = false;
            }
        });
        // It looked when it heard that this phone is gone, maybe before our server knew why, and
        // would stay signed in until its next look.
        if computer {
            let shared = shared.clone();
            shared.handle.clone().spawn(async move { look(&shared, &removal.removed).await });
        }
    }
    took
}

/// Brings this phone up to date with the account.
pub(crate) async fn refresh(shared: &Arc<Shared>) -> Result<(), Trouble> {
    let _one = shared.account.one.lock().await;
    let Some(signed) = shared.account.signed() else { return Ok(()) };
    // Nothing else while somebody is in the account who shouldn't be.
    if lock(&shared.account.written).unwanted {
        return super::sign_everybody_out(shared).await;
    }
    let (_endpoint, server) = server(shared).await?;
    let mut news = say(shared, &server, &signed).await;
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
    // Before the list is replaced, which is what still has the name of a removed device.
    for removal in &listing.removals {
        news |= heed(shared, removal, Some(&listing.devices)).await;
    }
    change(shared, |written| {
        keep_list(written, &listing.account, listing.devices);
        // A phone that is off the account is no phone to say Done for.
        let listed = |key: &str| written.devices.iter().any(|device| device.key == key);
        if written.let_in.as_ref().is_some_and(|let_in| !listed(&let_in.key)) {
            written.let_in = None;
        }
        forget_kept(written);
        let mut kept = Vec::new();
        for sent in &mut written.removals {
            // A computer that says the phone is out has nothing more to hear.
            sent.waiting.retain(|computer| {
                let listed = written.devices.iter().find(|device| device.key == *computer);
                let told = listed.filter(|listed| listed.phones.is_some());
                told.is_none_or(|told| still_in(told, &sent.removal))
            });
            // One that has looked and still lets the phone in won't act on this.
            for computer in std::mem::take(&mut sent.looked) {
                let before = sent.waiting.len();
                sent.waiting.retain(|waits| *waits != computer);
                if sent.waiting.len() < before {
                    let name = sent.computers.get(&computer).cloned();
                    kept.push((computer, sent.removal.removed.clone(), sent.phone.clone(), name));
                }
            }
        }
        for (computer, removed, phone, name) in kept {
            let listed = written.devices.iter().find(|device| device.key == computer);
            let name = listed.map(|listed| plain_name(&listed.name, "Computer")).or(name);
            let name = name.unwrap_or_else(|| "A computer".to_owned());
            keep_line(written, &computer, &removed, phone, name);
        }
    });
    if news {
        // Not waited for: a computer may be off.
        let there = shared.clone();
        send(&there);
    }
    take(shared, &listing.grants).await;
    give(shared, &server, &signed).await;
    Ok(())
}

/// The computers that this phone has, except `not`.
fn paired(shared: &Shared, not: &str) -> Vec<String> {
    let model = shared.model();
    let paired = model.machines.iter().filter(|r| !r.removed && r.machine.id != not);
    paired.map(|record| record.machine.id.clone()).collect()
}

/// This phone's pairing with each computer that it is in.
fn my_doors(shared: &Shared) -> Vec<Door> {
    let model = shared.model();
    let sure = model.machines.iter().filter(|r| !r.removed && !r.unsure && !r.pairing.is_empty());
    sure.map(|r| Door { computer: r.machine.id.clone(), pairing: r.pairing.clone() }).collect()
}

/// A removal that one of this phone's own phones signed, or this phone itself: forget what it
/// names, and keep it for the computers. True if it was news. `listed` is the account's list that
/// came with it, if one did.
pub(crate) async fn heed(
    shared: &Arc<Shared>,
    removal: &Removal,
    listed: Option<&[Listed]>,
) -> bool {
    let Some(signed) = shared.account.signed() else { return false };
    let me = shared.net.key().public().to_string();
    // One that names this phone is from before this sign-in: our server signs out a device that
    // is taken off.
    if removal.account != signed.at.account || removal.removed == me || !removal_is_sound(removal) {
        return false;
    }
    let (computer, name, quiet) = {
        let written = lock(&shared.account.written);
        // Its own, too: the answer to a Remove can get lost.
        let trusted = removal.signer == me
            || (written.mine.iter().any(|phone| phone.key == removal.signer)
                && !signed_while_out(&written, removal));
        // Whoever passes one on signs it again, so the signer doesn't tell two apart.
        let done = written.removals.iter().any(|sent| {
            sent.removal.removed == removal.removed && sent.removal.made == removal.made
        });
        let compared = let_back_in(&written, removal);
        // A computer that signed in again since: a phone that joined after the removal would
        // drop it otherwise. One that was there before drops it all the same, as a sign-in by
        // mail is all that the list shows. Only on our server's word, so only for a computer:
        // it can as well leave the removal out.
        let rejoined = !written.mine.iter().any(|phone| phone.key == removal.removed)
            && listed.is_some_and(|devices| {
                let after =
                    |key: &str| devices.iter().find(|d| d.key == key && d.added > removal.made);
                after(&me).is_some() && after(&removal.removed).is_some_and(|d| d.kind == "machine")
            });
        let seen = (removal.removed.clone(), removal.made);
        if done || compared || written.rejoined.contains(&seen) {
            return false;
        }
        if rejoined {
            drop(written);
            change(shared, |written| {
                written.rejoined.push(seen);
                if written.rejoined.len() > MOST_DROPPED {
                    written.rejoined.remove(0);
                }
            });
            return false;
        }
        if !trusted {
            // A removed phone isn't one of this phone's own any more, whoever removed it: that
            // only takes away. Its removals of others count for nothing from here on. Once only:
            // the person may compare digits with it again.
            let seen = (removal.removed.clone(), removal.made);
            let new = !written.dropped.contains(&seen);
            drop(written);
            if new {
                change(shared, |written| {
                    written.mine.retain(|phone| phone.key != removal.removed);
                    written.dropped.push(seen);
                    if written.dropped.len() > MOST_DROPPED {
                        written.dropped.remove(0);
                    }
                });
            }
            return false;
        }
        let listed = written.devices.iter().find(|d| d.key == removal.removed);
        // What this phone itself is in, and not what our server says it is: a phone that is
        // called a computer there would be told to nobody.
        let computer = shared.model().machine(&removal.removed).is_some();
        let known = written.mine.iter().find(|phone| phone.key == removal.removed);
        let name = listed.map(|d| &d.name).or(known.map(|phone| &phone.name));
        let mut phones = written.devices.iter().flat_map(|d| d.phones.iter().flatten());
        let quiet = listed.is_some_and(|d| d.kind == "machine")
            && !phones.any(|phone| phone.phone == removal.removed);
        let name = name.map_or_else(|| "Phone".to_owned(), |name| plain_name(name, "Phone"));
        (computer, name, quiet)
    };
    let waiting = if computer { Vec::new() } else { paired(shared, &removal.removed) };
    // This phone passes it on now, under its own pairings. Not one that it signed itself and no
    // longer knows: what it signed while it was lost must not count because it is back.
    let by = if removal.signer == me { removal.by.clone() } else { Some(my_doors(shared)) };
    let passed = Removal { by, ..removal.clone() };
    change(shared, |written| {
        written.mine.retain(|phone| phone.key != removal.removed);
        put_removed(written, &removal.removed);
        let phone = (!computer).then_some(name);
        let computers = BTreeMap::new();
        let (unsaid, looked) = (false, Vec::new());
        let removal = passed;
        written.removals.push(Sent { removal, waiting, phone, computers, quiet, unsaid, looked });
    });
    if shared.remote(&removal.removed).is_ok() {
        let _ = shared.remove_machine(&removal.removed);
        push::forget(shared, &removal.removed).await;
    }
    true
}

/// Keeps the line that says that a computer didn't take a removal.
fn keep_line(
    written: &mut Written,
    computer: &str,
    removed: &str,
    phone: Option<String>,
    name: String,
) {
    written.kept.retain(|kept| kept.computer != computer || kept.removed != removed);
    let phone = phone.unwrap_or_else(|| "A phone".to_owned());
    let (computer, removed) = (computer.to_owned(), removed.to_owned());
    written.kept.push(Kept { computer, removed, phone, name });
    if written.kept.len() > MOST_KEPT {
        written.kept.remove(0);
    }
}

/// A computer that says the phone is out has taken it off, by whatever way.
fn forget_kept(written: &mut Written) {
    let devices = &written.devices;
    written.kept.retain(|kept| {
        let listed = devices.iter().find(|device| device.key == kept.computer);
        let told = listed.and_then(|listed| listed.phones.as_ref());
        told.is_none_or(|told| {
            told.len() >= MOST_REPORTED || told.iter().any(|listed| listed.phone == kept.removed)
        })
    });
}

/// Whether a removal names a pairing with this computer. It names none if it is from an app of
/// before, or if the computer hadn't said yet who was in it.
fn names(removal: &Removal, computer: &str) -> bool {
    removal.at.iter().flatten().any(|door| door.computer == computer)
}

/// Whether a removal takes this pairing that a computer lists: the one that it names, or any where
/// it names none.
fn takes(removal: &Removal, computer: &str, listed: &CanGetIn) -> bool {
    let named = |door: &Door| door.computer == computer && door.pairing == listed.pairing;
    listed.phone == removal.removed
        && (!names(removal, computer) || removal.at.iter().flatten().any(named))
}

/// Whether a computer still lists a pairing that a removal takes.
pub(super) fn still_in(computer: &Listed, removal: &Removal) -> bool {
    computer.phones.iter().flatten().any(|listed| takes(removal, &computer.key, listed))
}

/// Takes a device off the account, and off this phone and the computers.
pub(super) async fn remove(shared: &Arc<Shared>, device: &str) -> Result<(), Trouble> {
    let signed = super::signed(shared)?;
    let (_endpoint, server) = server(shared).await?;
    // The removal has to name the pairings as they are now. With no fresh list, the last one does.
    let me = plain_name(&shared.setup.phone, "Phone");
    match server.list(shared.net.key(), &signed.at, &me).await {
        Ok(listing) if listing.account == signed.at.account => {
            change(shared, |written| {
                keep_list(written, &listing.account, listing.devices);
            });
        }
        // A phone that was taken off has no say any more.
        Err(error @ AccountError::SignedOut) => return Err(trouble(error)),
        _ => {}
    }
    let (computer, name, computers, doors, quiet) = {
        let written = lock(&shared.account.written);
        let listed = written.devices.iter().find(|listed| listed.key == device);
        // What this phone is in: see `heed`.
        let computer = shared.model().machine(device).is_some();
        // A phone that isn't on the account is known by what a computer calls it.
        let mut name = listed.map(|listed| listed.name.clone());
        let mut computers = BTreeMap::new();
        let mut doors = Vec::new();
        for other in written.devices.iter().filter(|d| d.kind == "machine" && d.key != device) {
            computers.insert(other.key.clone(), plain_name(&other.name, "Computer"));
            for phone in other.phones.iter().flatten().filter(|phone| phone.phone == device) {
                name.get_or_insert_with(|| phone.name.clone());
                let pairing = phone.pairing.clone();
                doors.push(Door { computer: other.key.clone(), pairing });
            }
        }
        let quiet = listed.is_some_and(|d| d.kind == "machine") && doors.is_empty();
        (computer, plain_name(&name.unwrap_or_default(), "Phone"), computers, doors, quiet)
    };
    let removal = Removal {
        account: signed.at.account.clone(),
        removed: device.to_owned(),
        made: now(),
        signer: String::new(),
        sig: String::new(),
        at: (!computer).then_some(doors),
        by: Some(my_doors(shared)),
        earlier: Vec::new(),
    };
    let removal = sign_removal(shared.net.key(), removal)
        .ok_or_else(|| Trouble::here("That can't be removed."))?;
    // Every computer has to hear that a phone is gone: those that this phone is in from it, and
    // the others on the account are asked to look.
    let mut waiting = if computer { Vec::new() } else { paired(shared, device) };
    if !computer {
        let others = computers.keys().filter(|key| !waiting.contains(key)).cloned();
        let others: Vec<String> = others.collect();
        waiting.extend(others);
    }
    // Kept and sent to the computers before our server has it, which may be down.
    let kept = change(shared, |written| {
        written.mine.retain(|phone| phone.key != device);
        written.devices.retain(|listed| listed.key != device);
        put_removed(written, device);
        // A computer that goes has nothing left to hear.
        for sent in &mut written.removals {
            sent.waiting.retain(|waits| waits != device);
        }
        let phone = (!computer).then_some(name);
        let unsaid = true;
        let looked = Vec::new();
        written.removals.push(Sent { removal, waiting, phone, computers, quiet, unsaid, looked });
    });
    if computer && shared.remote(device).is_ok() {
        let _ = shared.remove_machine(device);
        push::forget(shared, device).await;
    }
    send(shared);
    // Told before this returns, if our server can be reached.
    let said = {
        let _one = shared.account.one.lock().await;
        say(shared, &server, &signed).await
    };
    if said {
        send(shared);
    }
    if !kept {
        return Err(Trouble::here(
            "It is being removed, but this phone couldn't save that. Free some space, or it can \
             be forgotten when the app closes.",
        ));
    }
    Ok(())
}

/// Delivers in the background. What the computers answered is on the account then.
pub(crate) fn send(shared: &Arc<Shared>) {
    let shared = shared.clone();
    shared.handle.clone().spawn(async move {
        if deliver(&shared).await {
            let _ = refresh(&shared).await;
        }
    });
}

/// Sends the computers the removals that they haven't confirmed, and returns whether one heard.
pub(crate) async fn deliver(shared: &Arc<Shared>) -> bool {
    let mut waiting: BTreeMap<String, Vec<Removal>> = BTreeMap::new();
    for sent in &lock(&shared.account.written).removals {
        for computer in &sent.waiting {
            waiting.entry(computer.clone()).or_default().push(sent.removal.clone());
        }
    }
    // Side by side: one that is off must not hold up the others. Each hears its own in the order
    // kept, because once a phone is out it takes nothing more that this phone signed.
    let mut tries = JoinSet::new();
    for (computer, removals) in waiting {
        let shared = shared.clone();
        tries.spawn(async move {
            let mut heard = false;
            for removal in removals {
                match pass_on(&shared, &computer, removal).await {
                    Some(news) => heard |= news,
                    // Without an answer to this one, a later one could overtake it.
                    None => break,
                }
            }
            heard
        });
    }
    let mut heard = false;
    // One is cancelled when the app closes, and has nothing to say then.
    while let Some(done) = tries.join_next().await {
        heard |= done.unwrap_or(false);
    }
    heard
}

/// Tells a computer of a removal and keeps what it said. True if it heard, and nothing if it
/// couldn't be connected to.
async fn pass_on(shared: &Arc<Shared>, computer: &str, removal: Removal) -> Option<bool> {
    let done = reach(shared, computer, &removal).await;
    if !matches!(done, Reach::Off | Reach::No) {
        lock(&shared.account.off).remove(computer);
    }
    match done {
        Reach::Heard => {
            change(shared, |written| {
                written
                    .kept
                    .retain(|kept| kept.computer != computer || kept.removed != removal.removed);
                for sent in written.removals.iter_mut().filter(|s| s.removal == removal) {
                    sent.waiting.retain(|waits| waits != computer);
                }
                // It said that it has done it. Its next list says so too.
                for device in written.devices.iter_mut().filter(|d| d.key == computer) {
                    if let Some(phones) = &mut device.phones {
                        phones.retain(|listed| !takes(&removal, computer, listed));
                    }
                }
            });
            Some(true)
        }
        // Its person decides there now: this phone says so and stops asking.
        Reach::Again => {
            let name = shared.model().name_of(computer);
            change(shared, |written| {
                let mut phone = None;
                for sent in written.removals.iter_mut().filter(|s| s.removal == removal) {
                    sent.waiting.retain(|waits| waits != computer);
                    phone = phone.or_else(|| sent.phone.clone());
                }
                keep_line(written, computer, &removal.removed, phone, name);
            });
            Some(false)
        }
        // The list that is fetched next says whether it took the phone off.
        Reach::Looked => {
            change(shared, |written| {
                for sent in written.removals.iter_mut().filter(|s| s.removal == removal) {
                    if !sent.looked.iter().any(|looked| looked == computer) {
                        sent.looked.push(computer.to_owned());
                    }
                }
            });
            Some(true)
        }
        Reach::Off => {
            if lock(&shared.account.off).insert(computer.to_owned()) {
                tell(shared);
            }
            None
        }
        Reach::No => Some(false),
    }
}

enum Reach {
    Heard,
    /// It has looked at the account.
    Looked,
    /// It keeps the phone: that was paired there again, or it didn't take the removal.
    Again,
    /// It couldn't be connected to.
    Off,
    /// This phone has no way to tell it.
    No,
}

/// Tells one computer of one removal. One on the account is asked to look at it there, which
/// works whether or not this phone is in it; this phone tells it itself if it is in it.
async fn reach(shared: &Arc<Shared>, computer: &str, removal: &Removal) -> Reach {
    let (listed, removed, unsaid) = {
        let written = lock(&shared.account.written);
        let listed = written.devices.iter().any(|device| device.key == computer);
        let unsaid = written.removals.iter().any(|sent| sent.unsaid && sent.removal == *removal);
        (listed, written.removed.iter().any(|removed| removed == computer), unsaid)
    };
    // One that names none of its pairings may find nothing to take when the computer looks at the
    // account, so a phone that the computer knows brings it as well.
    let brings = !names(removal, computer) && shared.remote(computer).is_ok();
    // One that looks at an account which doesn't have the removal yet would pass for told.
    if listed && !brings && !unsaid {
        match look(shared, computer).await {
            Reach::No => {}
            done => return done,
        }
    }
    if shared.remote(computer).is_ok() {
        // Signed with this phone's key: a computer may not know the phone that signed first. Who
        // did goes along, so that it can tell whether that one still has a say.
        let mut passed = removal.clone();
        let me = shared.net.key().public().to_string();
        if passed.signer != me && !passed.earlier.contains(&passed.signer) {
            passed.earlier.push(passed.signer.clone());
        }
        let Some(sent) = sign_removal(shared.net.key(), passed) else { return Reach::No };
        let call = Call::Forget { removal: Box::new(sent) };
        return match shared.call(computer, call, STEP).await {
            Ok(Got::Done) => Reach::Heard,
            Ok(Got::No { failure }) if failure.why == Why::AddedAgain => Reach::Again,
            Ok(_) => Reach::No,
            Err(_) => Reach::Off,
        };
    }
    // A computer that was removed here has nothing to hear.
    if removed { Reach::Heard } else { Reach::No }
}

/// Asks a computer to look at the account.
async fn look(shared: &Arc<Shared>, computer: &str) -> Reach {
    let Some(signed) = shared.account.signed() else { return Reach::No };
    let Ok(computer) = computer.parse::<EndpointId>() else { return Reach::No };
    loop {
        let Ok(endpoint) = shared.net.endpoint().await else { return Reach::No };
        let asked = async {
            let connection = timeout(STEP, endpoint.connect(address(computer), JOIN_ALPN)).await;
            let Ok(Ok(connection)) = connection else { return Reach::Off };
            let looked = ask_to_look(&connection, signed.at.account.clone());
            let looked = timeout(STEP * 2, looked).await;
            connection.close(0u32.into(), b"");
            match looked {
                Ok(Ok(())) => Reach::Looked,
                _ => Reach::No,
            }
        };
        // The endpoint isn't held: a computer that is off would keep a phone that changes its
        // network on the old one for as long as this waits. It is asked again from the new one.
        tokio::select! {
            reach = asked => return reach,
            () = shared.net.renewed(&endpoint) => {}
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
pub(super) async fn take(shared: &Arc<Shared>, grants: &[Grant]) {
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
            show(shared, grant).await;
        }
    }
}

async fn show(shared: &Arc<Shared>, grant: &Grant) -> Option<()> {
    let computer: EndpointId = grant.computer.parse().ok()?;
    // The endpoint closes when nobody has it any more, so it is kept until the answer is there.
    let (_endpoint, connection) = loop {
        let endpoint = shared.net.endpoint().await.ok()?;
        tokio::select! {
            connection = timeout(STEP, endpoint.connect(address(computer), JOIN_ALPN)) => {
                break (endpoint, connection.ok()?.ok()?);
            }
            // Again from the new one.
            () = shared.net.renewed(&endpoint) => {}
        }
    };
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
    super::got_computer(shared, &id);
    push::retry(shared);
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Core, CoreSetup, SecretStore, Unreadable};
    use kr_net::iroh::SecretKey;
    use kr_net::testing;

    #[derive(Default)]
    struct Keychain(std::sync::Mutex<BTreeMap<String, Vec<u8>>>);

    impl SecretStore for Keychain {
        fn load(&self, name: String) -> Result<Option<Vec<u8>>, Unreadable> {
            Ok(self.0.lock().unwrap().get(&name).cloned())
        }
        fn save(&self, name: String, value: Vec<u8>) -> bool {
            self.0.lock().unwrap().insert(name, value);
            true
        }
        fn delete(&self, name: String) {
            self.0.lock().unwrap().remove(&name);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_computer_that_is_off_does_not_keep_the_phone_on_an_old_endpoint() {
        testing::local();
        let folder = std::env::temp_dir().join(format!("kr-look-{}", std::process::id()));
        let setup = CoreSetup {
            folder: folder.to_string_lossy().into_owned(),
            phone: "Pat's iPhone".into(),
            system: "iOS 27.2".into(),
            version: "0.1.0 (1)".into(),
        };
        let core = Core::new(setup, Arc::new(Keychain::default())).expect("a core");
        core.send_code("pat@example.com".into()).await.expect("a code");
        core.sign_in("pat@example.com".into(), testing::CODE.into()).await.expect("signed in");
        let shared = core.shared.clone();
        let old = shared.net.endpoint().await.expect("bound");
        let off = SecretKey::generate().public().to_string();
        let looking = tokio::spawn({
            let shared = shared.clone();
            async move { look(&shared, &off).await }
        });
        sleep(Duration::from_millis(1200)).await;

        // The network changes while the dial waits for the computer.
        shared.net.moved();
        shared.net.renew().await;
        assert_ne!(*shared.net.renewals().borrow(), old.number(), "the old endpoint stayed");
        // The dial lets go of the old one, which would otherwise go back to the relay, and goes on.
        let let_go = async {
            while Arc::strong_count(&old) > 1 {
                sleep(Duration::from_millis(20)).await;
            }
        };
        timeout(Duration::from_secs(2), let_go).await.expect("the old endpoint is let go");
        assert!(!looking.is_finished());
        looking.abort();
        let _ = std::fs::remove_dir_all(folder);
    }
}
