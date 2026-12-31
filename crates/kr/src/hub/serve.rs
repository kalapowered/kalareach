// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The local socket of the main process. It is only for this person.

use super::listen::{Listener, Stream};
use super::proto::{FromMain, ToMain};
use super::session::{Hook, HookReply, Mail};
use super::{Hub, Times, Who, attach};
use crate::hub::call::no;
use crate::link::{Link, PairNews};
use kr_net::AccountError;
use kr_wire::{Got, Why};
use std::io;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};
use tokio::time::{Instant, sleep, timeout};

/// How long `kr status` waits for the holders that aren't taken in yet.
const SOON: Duration = Duration::from_secs(3);

pub async fn accept(hub: Arc<Hub>, mut listener: Listener) {
    loop {
        match listener.accept().await {
            Ok(stream) => {
                tokio::spawn(client(hub.clone(), stream));
            }
            Err(error) => {
                tracing::warn!("the local socket: {error}");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

async fn client(hub: Arc<Hub>, stream: Stream) {
    let (read, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read);
    let hello = FromMain::Hello { version: crate::update::VERSION.to_owned() };
    if say(&mut write, &hello).await.is_err() {
        return;
    }
    while let Some(to) = hear(&mut read).await {
        if answer(&hub, to, &mut read, &mut write).await.is_err() {
            return;
        }
    }
}

async fn say(write: &mut WriteHalf<Stream>, from: &FromMain) -> io::Result<()> {
    write.write_all(&kr_wire::frame(from)).await
}

/// The next frame, or nothing when the other side is done.
async fn hear(read: &mut BufReader<ReadHalf<Stream>>) -> Option<ToMain> {
    let len = read.read_u32().await.ok()? as usize;
    if len > kr_wire::MAX_FRAME {
        return None;
    }
    let mut json = vec![0; len];
    read.read_exact(&mut json).await.ok()?;
    kr_wire::unframe(&json).ok()
}

/// Ends when the other side closes the connection.
async fn gone(read: &mut BufReader<ReadHalf<Stream>>) {
    let mut byte = [0; 1];
    let _ = read.read(&mut byte).await;
}

/// The link once it is up, or why there won't be one. Right after a start this socket answers
/// before there is anything for phones.
async fn link<'a>(
    hub: &'a Hub,
    read: &mut BufReader<ReadHalf<Stream>>,
) -> io::Result<Result<&'a Link, String>> {
    loop {
        if let Some(link) = hub.link() {
            return Ok(Ok(link));
        }
        if let Some(why) = hub.no_link() {
            return Ok(Err(why.to_owned()));
        }
        tokio::select! {
            () = sleep(Duration::from_millis(50)) => {}
            () = gone(read) => return Err(io::ErrorKind::UnexpectedEof.into()),
        }
    }
}

async fn answer(
    hub: &Arc<Hub>,
    to: ToMain,
    read: &mut BufReader<ReadHalf<Stream>>,
    write: &mut WriteHalf<Stream>,
) -> io::Result<()> {
    match to {
        ToMain::Ping => {
            hub.ping();
            say(write, &FromMain::Done).await
        }
        ToMain::Status => {
            // Who is signed in and which phones can get in is known once the link is up. Right
            // after a start `kr sign-in` would otherwise ask for a second code.
            let _ = link(hub, read).await?;
            // A holder that doesn't answer is left to go on by itself: status doesn't wait for it.
            let all = tokio::spawn({
                let hub = hub.clone();
                async move { attach::all(&hub).await }
            });
            let _ = timeout(SOON, all).await;
            say(write, &FromMain::Status { status: Box::new(hub.status()) }).await
        }
        ToMain::Call { call, key } => {
            let times = Times { read: Instant::now(), by: None };
            let got = hub.call(&Who::Here, call, key.as_deref(), times).await;
            say(write, &FromMain::Got { got }).await
        }
        ToMain::Window { start } => {
            let started = crate::hub::start::for_window(hub, *start).await;
            say(write, if started { &FromMain::Done } else { &FromMain::Nothing }).await
        }
        ToMain::Announce { session } => {
            attach::attach(hub, &session).await;
            say(write, &FromMain::Done).await
        }
        ToMain::Snapshot { session } => {
            attach::attach(hub, &session).await;
            match hub.snapshot(&session, kr_wire::term::MAX - 1024).await {
                Some((offset, size, bytes)) => {
                    say(write, &FromMain::Snapshot { offset, size, len: bytes.len() }).await?;
                    write.write_all(&bytes).await
                }
                None => say(write, &FromMain::Nothing).await,
            }
        }
        ToMain::Waiting { folder } => {
            let numbers = hub.waiting_for_a_window(&folder).await;
            say(write, &FromMain::Waiting { numbers }).await
        }
        ToMain::Running { own } => {
            say(write, &FromMain::Running { numbers: hub.running(&own) }).await
        }
        ToMain::Hook { agent, session, id, event, about, panes_of } => {
            // A program with panes may outlive the session that it was started in, and what runs in
            // its panes goes on to name that one.
            let there = match attach::attach(hub, &session).await {
                true => Some(session),
                false => {
                    let panes = panes_of.as_deref().or(event["kr_panes_of"].as_str());
                    panes.and_then(|name| hub.that_shows(name))
                }
            };
            let Some(session) = there else { return say(write, &FromMain::NotHere).await };
            let (reply, mut printing) = HookReply::new();
            let hook = Hook { of: agent, id, event, about: about.map(|about| *about), reply };
            let delivered = match hub.mail_of(&session) {
                Some(mail) => mail.send(Mail::Hook(hook)).await.is_ok(),
                None => false,
            };
            if !delivered {
                return say(write, &FromMain::NotHere).await;
            }
            tokio::select! {
                answer = &mut printing => match answer {
                    Ok((value, printed)) => {
                        say(write, &FromMain::Print { value }).await?;
                        let said = timeout(Duration::from_secs(10), hear(read)).await;
                        if matches!(said, Ok(Some(ToMain::Printed))) {
                            let _ = printed.send(());
                        }
                        Ok(())
                    }
                    Err(_) => say(write, &FromMain::Nothing).await,
                },
                // Dropping `printing` tells the module that the hook is gone.
                () = gone(read) => Err(io::ErrorKind::UnexpectedEof.into()),
            }
        }
        ToMain::Aliases { session, shell, inner, aliases } => {
            attach::attach(hub, &session).await;
            if let Some(mail) = hub.mail_of(&session) {
                let _ = mail.send(Mail::Aliases { shell, inner, aliases }).await;
            }
            say(write, &FromMain::Done).await
        }
        ToMain::Pair => {
            // From here, as the connection for phones may still be coming up.
            let _counted = hub.with_a_code();
            let link = match link(hub, read).await? {
                Ok(link) => link,
                // Why is in the log, which `kr status --details` names.
                Err(_) => {
                    let text = "Phones can't reach this computer. Press Ctrl+C, then type kr status --details.".to_owned();
                    let news = serde_json::to_value(PairNews::Trouble { text }).unwrap_or_default();
                    say(write, &FromMain::Pair { news }).await?;
                    gone(read).await;
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
            };
            let (mut news, answer) = link.pair();
            loop {
                tokio::select! {
                    next = news.recv() => {
                        let Some(next) = next else { return say(write, &FromMain::Done).await };
                        let news = serde_json::to_value(&next).unwrap_or_default();
                        say(write, &FromMain::Pair { news }).await?;
                    }
                    // Waiting for the first bytes can be broken off; reading the frame can't.
                    there = async { read.fill_buf().await.is_ok_and(|bytes| !bytes.is_empty()) } => {
                        let said = if there { hear(read).await } else { None };
                        // Dropping the receiver ends the code.
                        let Some(ToMain::Confirm { digits }) = said else {
                            return Err(io::ErrorKind::UnexpectedEof.into());
                        };
                        // Full means that this terminal has answered already.
                        let _ = answer.try_send(digits);
                    }
                }
            }
        }
        ToMain::SignIn { email } => {
            let _counted = hub.with_a_code();
            let got = match link(hub, read).await? {
                Ok(link) => signed(link.send_code(&email).await),
                Err(_) => no(Why::Other, "This computer can't sign in. Type kr status --details."),
            };
            say(write, &FromMain::Got { got }).await
        }
        ToMain::SignInCode { email, code, alone } => {
            let got = match link(hub, read).await? {
                Ok(link) => match link.sign_in(&email, &code, alone).await {
                    Err(AccountError::Full) if !alone => {
                        return say(write, &FromMain::Full).await;
                    }
                    step => signed(step),
                },
                Err(_) => no(Why::Other, "This computer can't sign in. Type kr status --details."),
            };
            say(write, &FromMain::Got { got }).await
        }
        ToMain::SignOut => {
            let mut phones = false;
            // Asked here, not by `kr sign-out` first: the sign-in may still be loading.
            let signed_out = match link(hub, read).await? {
                Ok(link) if link.signed_in().is_none() => Ok(None),
                Ok(link) => {
                    phones = !link.phones().is_empty();
                    link.sign_out().await.map(Some).map_err(|error| error.to_string())
                }
                Err(why) => Err(why),
            };
            let text = |text: &str| Got::Text { text: text.to_owned() };
            let got = match signed_out {
                Ok(Some(true)) if phones => Got::Done,
                Ok(Some(true)) => text("Signed out."),
                Ok(Some(false)) => {
                    let still = match phones {
                        true => "\nYour phones can still get in. Type kr remove to remove one.",
                        false => "",
                    };
                    text(&format!(
                        "Signed out here. KalaReach's server couldn't be reached, so your phone \
                         may still \
                         list this computer.{still}"
                    ))
                }
                Ok(None) => text("This computer isn't signed in."),
                Err(why) => {
                    tracing::warn!("couldn't sign out: {why}");
                    no(Why::Other, "Couldn't sign out. Try again.")
                }
            };
            say(write, &FromMain::Got { got }).await
        }
        ToMain::Remove { phone } => {
            let removed = match hub.link() {
                Some(link) => link.remove(&phone).await,
                None => None,
            };
            say(write, &FromMain::Removed { phone: removed }).await
        }
        ToMain::Confirm { .. } | ToMain::Printed | ToMain::Unknown => {
            say(write, &FromMain::Nothing).await
        }
    }
}

/// A step of signing in. A wrong code can be tried again; an expired one needs a new mail.
fn signed(step: Result<(), AccountError>) -> Got {
    match step {
        Ok(()) => Got::Done,
        Err(error @ AccountError::WrongCode) => no(Why::NotNow, &error.to_string()),
        Err(error) => no(Why::Other, &error.to_string()),
    }
}
