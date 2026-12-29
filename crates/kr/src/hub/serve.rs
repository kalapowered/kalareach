// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The local socket of the main process. It is only for this person.

use super::proto::{FromMain, ToMain};
use super::session::{Hook, HookReply, Mail};
use super::{Hub, Who, attach};
use crate::paths;
use std::io;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::time::timeout;

pub fn bind() -> io::Result<UnixListener> {
    let socket = paths::main_socket();
    // Left by a main process that was killed. The lock says that no other one runs.
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket)?;
    crate::system::make_private(&socket)?;
    Ok(listener)
}

pub async fn accept(hub: Arc<Hub>, listener: UnixListener) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                tokio::spawn(client(hub.clone(), stream));
            }
            Err(error) => {
                tracing::warn!("the local socket: {error}");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

async fn client(hub: Arc<Hub>, stream: UnixStream) {
    // The folder keeps others out already. This holds also if somebody opens the folder up.
    // SAFETY: getuid has no conditions.
    let me = unsafe { libc::getuid() };
    if !stream.peer_cred().is_ok_and(|peer| peer.uid() == me) {
        return;
    }
    let (read, mut write) = stream.into_split();
    let mut read = BufReader::new(read);
    let hello = FromMain::Hello { version: env!("CARGO_PKG_VERSION").to_owned() };
    if say(&mut write, &hello).await.is_err() {
        return;
    }
    while let Some(to) = hear(&mut read).await {
        if answer(&hub, to, &mut read, &mut write).await.is_err() {
            return;
        }
    }
}

async fn say(write: &mut OwnedWriteHalf, from: &FromMain) -> io::Result<()> {
    write.write_all(&kr_wire::frame(from)).await
}

/// The next frame, or nothing when the other side is done.
async fn hear(read: &mut BufReader<OwnedReadHalf>) -> Option<ToMain> {
    let len = read.read_u32().await.ok()? as usize;
    if len > kr_wire::MAX_FRAME {
        return None;
    }
    let mut json = vec![0; len];
    read.read_exact(&mut json).await.ok()?;
    kr_wire::unframe(&json).ok()
}

/// Ends when the other side closes the connection.
async fn gone(read: &mut BufReader<OwnedReadHalf>) {
    let mut byte = [0; 1];
    let _ = read.read(&mut byte).await;
}

async fn answer(
    hub: &Arc<Hub>,
    to: ToMain,
    read: &mut BufReader<OwnedReadHalf>,
    write: &mut OwnedWriteHalf,
) -> io::Result<()> {
    match to {
        ToMain::Status => {
            attach::all(hub).await;
            say(write, &FromMain::Status { status: hub.status() }).await
        }
        ToMain::Call { call, key } => {
            let got = hub.call(&Who::Here, call, key.as_deref()).await;
            say(write, &FromMain::Got { got }).await
        }
        ToMain::Announce { session } => {
            attach::attach(hub, &session).await;
            say(write, &FromMain::Done).await
        }
        ToMain::Snapshot { session } => {
            attach::attach(hub, &session).await;
            match hub.snapshot(&session).await {
                Some((offset, size, bytes)) => {
                    say(write, &FromMain::Snapshot { offset, size, len: bytes.len() }).await?;
                    write.write_all(&bytes).await
                }
                None => say(write, &FromMain::Nothing).await,
            }
        }
        ToMain::Hook { agent, session, id, event } => {
            attach::attach(hub, &session).await;
            let (reply, mut printing) = HookReply::new();
            let hook = Hook { agent, id, event, reply };
            let delivered = match hub.mail_of(&session) {
                Some(mail) => mail.send(Mail::Hook(hook)).await.is_ok(),
                None => false,
            };
            if !delivered {
                return say(write, &FromMain::Nothing).await;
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
        ToMain::Pair => {
            let Some(link) = hub.link() else { return say(write, &FromMain::Nothing).await };
            let mut news = link.pair();
            loop {
                tokio::select! {
                    next = news.recv() => {
                        let Some(next) = next else { return say(write, &FromMain::Done).await };
                        let news = serde_json::to_value(&next).unwrap_or_default();
                        say(write, &FromMain::Pair { news }).await?;
                    }
                    // Dropping the receiver ends the code.
                    () = gone(read) => return Err(io::ErrorKind::UnexpectedEof.into()),
                }
            }
        }
        ToMain::Remove { phone } => {
            let removed = match hub.link() {
                Some(link) => link.remove(&phone).await,
                None => None,
            };
            say(write, &FromMain::Removed { phone: removed }).await
        }
        ToMain::Printed | ToMain::Unknown => say(write, &FromMain::Nothing).await,
    }
}
