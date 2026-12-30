// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A phone of the same account that wants in: it compares six digits with the person at this
//! computer, or shows a grant that a phone which may get in signed for it.

use super::pairing::PairNews;
use super::{Link, Tell};
use crate::hub::now;
use crate::system;
use kr_net::iroh::endpoint::Connection;
use kr_net::{
    AccountError, Comparison, JoinError, Me, NewPhone, SignedIn, Stream, answer, grant_is_sound,
    new_pairing, plain_name,
};
use kr_wire::{Grant, Join, JoinRefused};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::timeout;

/// A comparison ends after this long, whatever happens.
const LONGEST: Duration = Duration::from_secs(5 * 60);

/// The connection stays as narrow as for anybody unknown: a few short frames.
pub async fn serve(link: Link, connection: Connection) {
    // Longer than a comparison, so that `kr pair` still hears how one ended.
    let _ = timeout(LONGEST + Duration::from_secs(60), join(&link, &connection)).await;
}

async fn join(link: &Link, connection: &Connection) {
    let first = async {
        let mut stream = Stream::accept(connection).await?;
        let first = stream.next().await?;
        Ok::<_, JoinError>((stream, first))
    };
    let Ok(Ok((mut stream, first))) = timeout(Duration::from_secs(10), first).await else { return };
    match first {
        first @ Join::Start { .. } => compare(link, connection, stream, first).await,
        Join::Look { account } => look(link, stream, &account).await,
        Join::Vouched { grant } => match vouched(link, connection, &grant).await {
            Ok((pairing, name)) => {
                let _ = stream.send(&Join::Kept { pairing, name }).await;
                stream.finish().await;
            }
            Err(why) => stream.refuse(why).await,
        },
        _ => {}
    }
}

/// A phone that removed a device asks this computer to look at the account now, so that the other
/// is cut off within seconds. It learns nothing but that this computer has looked.
async fn look(link: &Link, mut stream: Stream, account: &str) {
    if link.inner.account.signed().is_none_or(|signed| signed.account != account) {
        return stream.refuse(JoinRefused::NotWaiting).await;
    }
    match link.look_now().await {
        // Taken off the account meanwhile: it has acted on what came with that. Not so for one
        // that the disk didn't take, which a restart would undo.
        Ok(()) | Err(AccountError::SignedOut) if !link.unsaved() => {
            let _ = stream.send(&Join::Looked).await;
            stream.finish().await;
        }
        _ => stream.refuse(JoinRefused::Other).await,
    }
}

/// Lets a phone in on a grant. Returns the pairing id and this computer's name.
async fn vouched(
    link: &Link,
    connection: &Connection,
    grant: &Grant,
) -> Result<(String, String), JoinRefused> {
    let signed = link.inner.account.signed().ok_or(JoinRefused::NotWaiting)?;
    let phones = &link.inner.phones;
    let them = connection.remote_id();
    let sound = |signed: &SignedIn| {
        grant.account == signed.account
            && grant.computer == link.inner.key.public().to_string()
            && grant.phone == them.to_string()
            && phones.pairing_of(&grant.signer).as_deref() == Some(grant.pairing.as_str())
            && !phones.is_removed(&them.to_string())
            && grant_is_sound(grant, now())
    };
    // Before our server is asked anything, so that a stranger can't make this computer call it.
    if !sound(&signed) {
        return Err(JoinRefused::Refused);
    }
    // Then with the removals and the sign-in as they are now.
    link.refresh().await.map_err(|_| JoinRefused::NotWaiting)?;
    let signed = link.inner.account.signed().ok_or(JoinRefused::NotWaiting)?;
    if !sound(&signed) {
        return Err(JoinRefused::Refused);
    }
    let phone = NewPhone {
        key: them,
        pairing: new_pairing(),
        name: plain_name(&grant.phone_name, "Phone"),
        system: String::new(),
    };
    match phones.add_granted(&phone, &grant.signer, &grant.pairing) {
        Ok(Some((pairing, new))) => {
            if new {
                let _ =
                    link.inner.tell.send(Tell::Paired { phone: pairing.clone(), name: phone.name });
                link.inner.net.wake();
            }
            Ok((pairing, link.inner.hub.machine().name))
        }
        Ok(None) => Err(JoinRefused::Refused),
        Err(error) => {
            tracing::warn!("couldn't keep a new phone: {error}");
            Err(JoinRefused::Other)
        }
    }
}

/// Compares digits with the person at this computer. Only while `kr pair` or `kr sign-in` waits,
/// and once for each.
async fn compare(link: &Link, connection: &Connection, mut stream: Stream, first: Join) {
    let Some(signed) = link.inner.account.signed() else {
        return stream.refuse(JoinRefused::NotWaiting).await;
    };
    // Nothing of this `kr pair` is spent on a stranger: the account has to be named first.
    let Join::Start { account, check: shows, .. } = &first else { return };
    let shows = *shows;
    if *account != signed.account || connection.remote_id() == link.inner.key.public() {
        return stream.refuse(JoinRefused::NotWaiting).await;
    }
    // One at a time, so that what the person types is about the digits that they see.
    let Ok(_only) = link.inner.pairing.comparing_now.try_lock() else {
        return stream.refuse(JoinRefused::NotWaiting).await;
    };
    let Some((news, mut answers)) = link.inner.pairing.take_comparison() else {
        return stream.refuse(JoinRefused::NotWaiting).await;
    };
    // A bare yes would let in whoever asked first, so an app that shows no digits to type isn't
    // added this way.
    if !shows {
        // `kr pair` stays, with its code for that phone to scan. Two lines, to fit 80 columns.
        let text = "That phone's KalaReach is too old to be added this way. Update it,\n  \
                    or scan the code above.";
        let _ = news.send(PairNews::Note { text: text.to_owned() }).await;
        return stream.refuse(JoinRefused::NotWaiting).await;
    }
    let machine = link.inner.hub.machine();
    let me = Me {
        account: signed.account,
        name: plain_name(&machine.name, "Computer"),
        system: machine.system.clone(),
    };
    let pairing = new_pairing();
    let mut shown = false;
    let compared = timeout(LONGEST, async {
        let mut comparison = answer(stream, first, link.inner.key.public(), &me, &pairing).await?;
        let asked = PairNews::Compare { digits: comparison.digits.clone() };
        news.send(asked).await.map_err(|_| JoinError::No)?;
        shown = true;
        // The phone says yes when its person tapped the number, and shows the two digits then.
        tokio::select! {
            theirs = comparison.theirs() => theirs?,
            () = news.closed() => return Err(JoinError::No),
        }
        news.send(PairNews::Type).await.map_err(|_| JoinError::No)?;
        let check = comparison.check.clone();
        let mine = async {
            if typed(&mut answers, &news).await == check {
                Ok(())
            } else {
                Err(JoinRefused::Declined)
            }
        };
        comparison.agree(mine).await?;
        Ok::<Comparison, JoinError>(comparison)
    });
    let mut comparison = match compared.await.unwrap_or(Err(JoinError::Broken)) {
        Ok(comparison) => comparison,
        // This `kr pair` has had its one comparison, so the person has to know. Its code stays:
        // anybody who knows the account can come this far, and mustn't end it.
        Err(_) if !shown => {
            let text = "A phone started to add this computer and stopped before any digits.\n  \
                        Scan the code above, or press Ctrl+C and type kr pair again.";
            let _ = news.send(PairNews::Note { text: text.to_owned() }).await;
            return;
        }
        Err(error) => {
            let text = match error {
                JoinError::No => {
                    "Those aren't the two digits on your phone, so nothing was added. If your \
                     phone showed none, somebody else asked: change your email password \
                     and type kr sign-out."
                }
                JoinError::Declined => "The phone showed other digits, or was told no.",
                _ => {
                    "The phone stopped answering, so it wasn't added. If your phone showed \
                     no number, somebody else asked: change your email password and type kr \
                     sign-out."
                }
            };
            let _ = news.send(PairNews::Failed { text: text.to_owned() }).await;
            return;
        }
    };
    let phone = NewPhone {
        key: connection.remote_id(),
        pairing: pairing.clone(),
        name: comparison.their_name.clone(),
        system: comparison.their_system.clone(),
    };
    let before = link.inner.phones.names();
    let lately = link.inner.phones.left_lately();
    let back = lately.iter().any(|left| left.is(&phone.key.to_string()));
    match link.inner.phones.add(&phone) {
        Ok(before) => {
            for old in before {
                old.close(kr_wire::closed::RESTARTING.into(), b"");
            }
        }
        Err(error) => {
            tracing::warn!("couldn't keep a new phone: {error}");
            let text = "The phone couldn't be saved. Try again.".to_owned();
            let _ = news.send(PairNews::Failed { text }).await;
            return;
        }
    }
    let _ = link.inner.tell.send(Tell::Paired { phone: pairing.clone(), name: phone.name.clone() });
    let _ = comparison.stream.send(&Join::Kept { pairing: pairing.clone(), name: me.name }).await;
    let removed = link.taken_off(before).await;
    // The person is at this computer now, so it can ask them something.
    let asks = system::ask_for_folders().await;
    let paired = PairNews::Paired { name: phone.name, id: pairing, asks, removed, back };
    let _ = news.send(paired).await;
    comparison.stream.finish().await;
}

/// What the person typed. Nothing if `kr pair` closed first.
async fn typed(answers: &mut mpsc::Receiver<String>, news: &mpsc::Sender<PairNews>) -> String {
    tokio::select! {
        typed = answers.recv() => typed.unwrap_or_default(),
        () = news.closed() => String::new(),
    }
}
