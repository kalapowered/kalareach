// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The connection of a paired phone. Its key is checked before anything from it is read, and every
//! stream it opens says first what it is for.

use super::phones::Caller;
use super::{Link, control, files, forward, terminal};
use kr_net::iroh::endpoint::{Connection, RecvStream, SendStream};
use kr_net::{Frames, send};
use kr_wire::{Open, Opened, Why, closed};
use std::time::Duration;
use tokio::time::timeout;

/// An `Open` is small: a name or a path at most.
const MAX_OPEN: usize = 64 * 1024;

pub async fn serve(link: Link, connection: Connection) {
    let Some(caller) = link.inner.phones.join(&connection) else {
        connection.close(closed::NOT_PAIRED.into(), b"");
        return;
    };
    kr_net::widen(&connection);
    while let Ok((to, from)) = connection.accept_bi().await {
        tokio::spawn(open(link.clone(), caller.clone(), connection.clone(), to, from));
    }
    link.inner.phones.leave(caller.conn);
}

async fn open(
    link: Link,
    caller: Caller,
    connection: Connection,
    mut to: SendStream,
    from: RecvStream,
) {
    let mut from = Frames::new(from);
    let first = timeout(Duration::from_secs(10), from.next_within::<Open>(MAX_OPEN)).await;
    let Ok(Ok(Some(open))) = first else { return };
    // It may have been removed while this waited.
    if !link.inner.phones.allows(&caller) {
        return;
    }
    match open {
        Open::Control { hello } => control::run(link, caller, connection, hello, to, from).await,
        Open::Terminal { session, from: at, size, screen } => {
            let request = terminal::Request { session, at, size, screen };
            terminal::run(link, caller, connection, request, to, from).await;
        }
        Open::Upload { session, name, size, id } => {
            let upload = files::Upload { session, name, size, id };
            files::upload(&link, &caller, upload, to, from.into_stream()).await;
        }
        Open::Download { path } => files::download(&path, to).await,
        Open::Forward { port } => forward::run(port, to, from.into_stream()).await,
        Open::Unknown => {
            let failure = failure(Why::Unsupported, "Type kr update on your computer first.");
            let _ = send(&mut to, &Opened::No { failure }).await;
            let _ = to.finish();
        }
    }
}

pub fn failure(why: Why, text: &str) -> kr_wire::Failure {
    kr_wire::Failure { why, text: text.to_owned() }
}
