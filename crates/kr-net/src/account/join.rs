// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Two devices of one account compare six digits. The side that dials commits to its nonce before
//! it sees the other's, so nobody in the middle can pick nonces until both sides show the same.

use crate::{Frames, plain_name, send};
use data_encoding::BASE64URL_NOPAD;
use iroh::EndpointId;
use iroh::endpoint::{Connection, SendStream};
use kr_wire::{CHECK_LABEL, COMMIT_LABEL, Grant, Join, JoinRefused, MAX_JOIN_FRAME, NUMBER_LABEL};
use ring::digest;
use ring::rand::{SecureRandom, SystemRandom};
use std::time::Duration;
use tokio::time::timeout;

/// Who this side says it is.
#[derive(Clone, Debug)]
pub struct Me {
    pub account: String,
    pub name: String,
    pub system: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinError {
    /// The person there said no.
    Declined,
    /// The person there tapped a wrong number.
    Wrong,
    /// My person said no.
    No,
    /// The other side isn't waiting for a comparison, or isn't on this account.
    NotWaiting,
    /// The other side didn't accept the grant.
    Refused,
    /// The connection broke, or the other side didn't follow the steps.
    Broken,
}

/// The one stream of a join connection.
pub struct Stream {
    connection: Connection,
    to: SendStream,
    from: Frames,
}

impl Stream {
    async fn open(connection: &Connection) -> Result<Stream, JoinError> {
        let (to, from) = connection.open_bi().await.map_err(|_| JoinError::Broken)?;
        Ok(Stream { connection: connection.clone(), to, from: Frames::new(from) })
    }

    /// The stream that the dialling side opens.
    pub async fn accept(connection: &Connection) -> Result<Stream, JoinError> {
        let (to, from) = connection.accept_bi().await.map_err(|_| JoinError::Broken)?;
        Ok(Stream { connection: connection.clone(), to, from: Frames::new(from) })
    }

    pub async fn send(&mut self, join: &Join) -> Result<(), JoinError> {
        send(&mut self.to, join).await.map_err(|_| JoinError::Broken)
    }

    /// The next frame. A `No` is the error that it says.
    pub async fn next(&mut self) -> Result<Join, JoinError> {
        match self.from.next_within::<Join>(MAX_JOIN_FRAME).await {
            Ok(Some(Join::No { why })) => Err(match why {
                JoinRefused::Declined => JoinError::Declined,
                JoinRefused::Wrong => JoinError::Wrong,
                JoinRefused::NotWaiting => JoinError::NotWaiting,
                JoinRefused::Refused => JoinError::Refused,
                JoinRefused::Other => JoinError::Broken,
            }),
            Ok(Some(join)) => Ok(join),
            _ => Err(JoinError::Broken),
        }
    }

    pub async fn refuse(&mut self, why: JoinRefused) {
        let _ = self.send(&Join::No { why }).await;
        self.finish().await;
    }

    /// Ends the stream and waits a moment for the other side to have it all.
    pub async fn finish(&mut self) {
        let _ = self.to.finish();
        let _ = timeout(Duration::from_secs(2), self.to.stopped()).await;
    }
}

/// Both sides show [`Comparison::digits`] now.
pub struct Comparison {
    pub stream: Stream,
    pub digits: String,
    /// Two more digits of the same exchange, which a phone shows and a computer asks for.
    pub check: String,
    /// The other side takes part in that: it shows them, or asks for them.
    pub their_check: bool,
    pub their_key: EndpointId,
    pub their_name: String,
    pub their_system: String,
    /// From a computer: the id that the pairing will have.
    pub pairing: String,
    their_yes: bool,
}

impl Comparison {
    /// Waits until the other side's person said yes.
    pub async fn theirs(&mut self) -> Result<(), JoinError> {
        if !self.their_yes {
            match self.stream.next().await? {
                Join::Yes => self.their_yes = true,
                _ => return Err(JoinError::Broken),
            }
        }
        Ok(())
    }

    /// Waits for my person's answer while the other side can still say no or hang up, says it, and
    /// returns once both sides said yes. A no comes with what the other side is told.
    pub async fn agree(
        &mut self,
        mine: impl Future<Output = Result<(), JoinRefused>>,
    ) -> Result<(), JoinError> {
        tokio::pin!(mine);
        let connection = self.stream.connection.clone();
        let said = loop {
            tokio::select! {
                said = &mut mine => break said,
                theirs = self.stream.next(), if !self.their_yes => match theirs? {
                    Join::Yes => self.their_yes = true,
                    _ => return Err(JoinError::Broken),
                },
                _ = connection.closed() => return Err(JoinError::Broken),
            }
        };
        if let Err(why) = said {
            self.stream.refuse(why).await;
            return Err(JoinError::No);
        }
        self.stream.send(&Join::Yes).await?;
        self.theirs().await
    }
}

/// The dialling side. `me` is this endpoint's key.
pub async fn dial(
    connection: &Connection,
    me: EndpointId,
    about: &Me,
) -> Result<Comparison, JoinError> {
    let them = connection.remote_id();
    let mut stream = Stream::open(connection).await?;
    let mine = random()?;
    let commit = BASE64URL_NOPAD.encode(&commit(&about.account, me, them, &mine));
    let Me { account, name, system } = about.clone();
    stream.send(&Join::Start { account, name, system, commit, check: true }).await?;
    let Join::Nonce { nonce, name, system, pairing, check } = stream.next().await? else {
        return Err(JoinError::Broken);
    };
    let theirs = decode(&nonce)?;
    stream.send(&Join::Reveal { nonce: BASE64URL_NOPAD.encode(&mine) }).await?;
    let (digits, check_digits) = digits(&about.account, me, them, &mine, &theirs);
    Ok(Comparison {
        digits,
        check: check_digits,
        their_check: check,
        stream,
        their_key: them,
        their_name: plain_name(&name, "Computer"),
        their_system: plain_name(&system, ""),
        pairing: if pairing.len() <= 64 { pairing } else { String::new() },
        their_yes: false,
    })
}

/// The answering side, for a `start` that it has decided to answer: it is waiting for a comparison.
pub async fn answer(
    mut stream: Stream,
    start: Join,
    me: EndpointId,
    about: &Me,
    pairing: &str,
) -> Result<Comparison, JoinError> {
    let them = stream.connection.remote_id();
    let Join::Start { account, name, system, commit: committed, check } = start else {
        return Err(JoinError::Broken);
    };
    if account != about.account || them == me {
        stream.refuse(JoinRefused::NotWaiting).await;
        return Err(JoinError::NotWaiting);
    }
    let mine = random()?;
    stream
        .send(&Join::Nonce {
            nonce: BASE64URL_NOPAD.encode(&mine),
            name: about.name.clone(),
            system: about.system.clone(),
            pairing: pairing.to_owned(),
            // Only a computer has a pairing to give, and it asks.
            check: !pairing.is_empty(),
        })
        .await?;
    let Join::Reveal { nonce } = stream.next().await? else { return Err(JoinError::Broken) };
    let theirs = decode(&nonce)?;
    if committed != BASE64URL_NOPAD.encode(&commit(&account, them, me, &theirs)) {
        stream.refuse(JoinRefused::Refused).await;
        return Err(JoinError::Broken);
    }
    let (digits, check_digits) = digits(&account, them, me, &theirs, &mine);
    Ok(Comparison {
        digits,
        check: check_digits,
        their_check: check,
        stream,
        their_key: them,
        their_name: plain_name(&name, "Phone"),
        their_system: plain_name(&system, ""),
        pairing: pairing.to_owned(),
        their_yes: false,
    })
}

/// A new phone shows a computer the grant that one of its phones signed. Returns the pairing id
/// and the computer's name.
pub async fn show_grant(
    connection: &Connection,
    grant: Grant,
) -> Result<(String, String), JoinError> {
    let mut stream = Stream::open(connection).await?;
    stream.send(&Join::Vouched { grant }).await?;
    match stream.next().await? {
        Join::Kept { pairing, name } if !pairing.is_empty() && pairing.len() <= 64 => {
            Ok((pairing, plain_name(&name, "Computer")))
        }
        _ => Err(JoinError::Broken),
    }
}

/// A phone that removed a device asks a computer to look at the account now.
pub async fn ask_to_look(connection: &Connection, account: String) -> Result<(), JoinError> {
    let mut stream = Stream::open(connection).await?;
    stream.send(&Join::Look { account }).await?;
    match stream.next().await? {
        Join::Looked => Ok(()),
        _ => Err(JoinError::Broken),
    }
}

fn random() -> Result<[u8; 32], JoinError> {
    let mut bytes = [0; 32];
    SystemRandom::new().fill(&mut bytes).map_err(|_| JoinError::Broken)?;
    Ok(bytes)
}

fn decode(nonce: &str) -> Result<[u8; 32], JoinError> {
    let bytes = BASE64URL_NOPAD.decode(nonce.as_bytes()).map_err(|_| JoinError::Broken)?;
    bytes.try_into().map_err(|_| JoinError::Broken)
}

/// `label 0x00 account Ka Kb ...`, hashed with SHA-256.
fn hash(label: &[u8], account: &str, dialled: EndpointId, answered: EndpointId) -> digest::Context {
    let mut context = digest::Context::new(&digest::SHA256);
    for part in [label, &[0], account.as_bytes(), dialled.as_bytes(), answered.as_bytes()] {
        context.update(part);
    }
    context
}

fn commit(account: &str, dialled: EndpointId, answered: EndpointId, mine: &[u8; 32]) -> Vec<u8> {
    let mut context = hash(COMMIT_LABEL, account, dialled, answered);
    context.update(mine);
    context.finish().as_ref().to_vec()
}

/// The six digits that are compared, and the two check digits.
fn digits(
    account: &str,
    dialled: EndpointId,
    answered: EndpointId,
    first: &[u8; 32],
    second: &[u8; 32],
) -> (String, String) {
    let number = |label: &[u8]| {
        let mut context = hash(label, account, dialled, answered);
        context.update(first);
        context.update(second);
        let digest = context.finish();
        let start: [u8; 8] = digest.as_ref()[..8].try_into().expect("a digest is longer");
        u64::from_be_bytes(start)
    };
    let six = format!("{:06}", number(NUMBER_LABEL) % 1_000_000);
    (six, format!("{:02}", number(CHECK_LABEL) % 100))
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;

    /// The bytes that docs/accounts.md gives, so that another implementation can check itself.
    #[test]
    fn the_digits_are_what_the_page_says() {
        let key = |seed| SecretKey::from_bytes(&[seed; 32]).public();
        let account = "0123456789abcdef0123456789abcdef";
        let (shown, check) = digits(account, key(1), key(2), &[3; 32], &[4; 32]);
        let number = |label: &str| {
            let mut bytes = format!("kalareach-join-1 {label}\0").into_bytes();
            bytes.extend_from_slice(account.as_bytes());
            for part in [key(1).as_bytes(), key(2).as_bytes(), &[3; 32], &[4; 32]] {
                bytes.extend_from_slice(part);
            }
            let digest = digest::digest(&digest::SHA256, &bytes);
            u64::from_be_bytes(digest.as_ref()[..8].try_into().expect("eight"))
        };
        assert_eq!(shown, format!("{:06}", number("number") % 1_000_000));
        assert_eq!(check, format!("{:02}", number("check") % 100));
        assert_ne!(shown, digits(account, key(2), key(1), &[3; 32], &[4; 32]).0);
    }
}
