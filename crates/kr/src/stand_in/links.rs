// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Who talks to a stand-in: the server on its pipes, the screen and the main process on their
//! sockets. All of it becomes one stream of [`Came`], in the order in which it came.

use super::{Listener, Said, Stream};
use futures_util::{SinkExt, StreamExt};
use kr_plugin_api::stand_in::Frames;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::ChildStdin;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_websockets::{Limits, Message, ServerBuilder};

/// A main process that is this many lines behind has stopped reading. It is let go, and joins
/// again if it can.
const BEHIND: usize = 8192;
/// So many bytes may wait for a screen. One that the person has suspended reads nothing for hours
/// and has to go on after that, so there is no limit in time.
const WAITS: usize = 256 << 20;

pub type Out = mpsc::UnboundedSender<Vec<u8>>;

/// The numbers say which connection, or which server. None is used twice.
pub enum Came {
    FromServer(u64, Vec<u8>),
    Screen(Shown),
    FromScreen(u64, Vec<u8>),
    ScreenGone(u64),
    Main(u64, Main),
    FromMain(u64, Vec<u8>),
    MainGone(u64),
}

pub fn number() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed) + 1
}

/// The connection of a screen. It ends when this is dropped.
pub struct Shown {
    pub conn: u64,
    pub process: Option<u32>,
    out: Out,
    waits: Arc<AtomicUsize>,
    _open: oneshot::Sender<()>,
}

/// The other end of it.
struct Outbox {
    lines: mpsc::UnboundedReceiver<Vec<u8>>,
    waits: Arc<AtomicUsize>,
    open: oneshot::Receiver<()>,
}

impl Shown {
    fn new(conn: u64, process: Option<u32>) -> (Shown, Outbox) {
        let (out, lines) = mpsc::unbounded_channel();
        let (_open, open) = oneshot::channel();
        let waits = Arc::new(AtomicUsize::new(0));
        let outbox = Outbox { lines, waits: waits.clone(), open };
        (Shown { conn, process, out, waits, _open }, outbox)
    }

    /// False if it is gone or doesn't read.
    pub fn send(&self, bytes: Vec<u8>) -> bool {
        let waits = self.waits.fetch_add(bytes.len(), Ordering::Relaxed);
        waits <= WAITS && self.out.send(bytes).is_ok()
    }
}

/// The connection to a main process.
pub struct Main {
    out: mpsc::Sender<Vec<u8>>,
    task: JoinHandle<()>,
}

impl Main {
    /// False if it doesn't keep up.
    pub fn tell(&self, line: Vec<u8>) -> bool {
        self.out.try_send(line).is_ok()
    }

    /// Closes it once it has all that it was told.
    pub async fn close(self) {
        drop(self.out);
        let _ = self.task.await;
    }
}

/// A task that ends when this is dropped.
pub struct Task(pub JoinHandle<()>);

impl Task {
    pub fn run(work: impl Future<Output = ()> + Send + 'static) -> Task {
        Task(tokio::spawn(work))
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Writes to the server's input until the sender is dropped, and then closes it.
pub fn to_server(mut input: ChildStdin) -> Out {
    let (out, mut lines) = mpsc::unbounded_channel::<Vec<u8>>();
    tokio::spawn(async move {
        while let Some(line) = lines.recv().await {
            if input.write_all(&line).await.is_err() || input.write_all(b"\n").await.is_err() {
                break;
            }
        }
    });
    out
}

/// Reads all that the server prints, also what nobody wants, or it would wait for a reader.
pub async fn from_server(number: u64, mut said: Said, came: mpsc::Sender<Came>) {
    while let Ok(Some(line)) = said.next_line().await {
        if came.send(Came::FromServer(number, line.into_bytes())).await.is_err() {
            break;
        }
    }
}

pub async fn screens(mut listener: Listener, frames: Frames, came: mpsc::Sender<Came>) {
    while let Ok((stream, process)) = listener.accept().await {
        let (conn, came) = (number(), came.clone());
        tokio::spawn(async move {
            match frames {
                Frames::WebSocket => web_socket(conn, stream, process, &came).await,
                Frames::Lines | Frames::Text => lines(conn, stream, process, &came).await,
            }
            let _ = came.send(Came::ScreenGone(conn)).await;
        });
    }
}

async fn web_socket(conn: u64, stream: Stream, process: Option<u32>, came: &mpsc::Sender<Came>) {
    let server = ServerBuilder::new().limits(Limits::unlimited());
    let Ok((_, socket)) = server.accept(stream).await else { return };
    let (mut send, mut receive) = socket.split();
    let (shown, mut outbox) = Shown::new(conn, process);
    if came.send(Came::Screen(shown)).await.is_err() {
        return;
    }
    let writing = async {
        while let Some(text) = outbox.lines.recv().await {
            outbox.waits.fetch_sub(text.len(), Ordering::Relaxed);
            let Ok(text) = String::from_utf8(text) else { continue };
            if send.send(Message::text(text)).await.is_err() {
                break;
            }
        }
    };
    let reading = async {
        while let Some(Ok(message)) = receive.next().await {
            if let Some(text) = message.as_text()
                && came.send(Came::FromScreen(conn, text.into())).await.is_err()
            {
                break;
            }
        }
    };
    either(writing, reading, outbox.open).await;
}

async fn lines(conn: u64, stream: Stream, process: Option<u32>, came: &mpsc::Sender<Came>) {
    let (read, mut write) = stream.into_split();
    let (shown, mut outbox) = Shown::new(conn, process);
    if came.send(Came::Screen(shown)).await.is_err() {
        return;
    }
    let writing = async {
        while let Some(mut line) = outbox.lines.recv().await {
            outbox.waits.fetch_sub(line.len(), Ordering::Relaxed);
            line.push(b'\n');
            if write.write_all(&line).await.is_err() {
                break;
            }
        }
    };
    let mut lines = BufReader::new(read).lines();
    let reading = async {
        while let Ok(Some(line)) = lines.next_line().await {
            if came.send(Came::FromScreen(conn, line.into_bytes())).await.is_err() {
                break;
            }
        }
    };
    either(writing, reading, outbox.open).await;
}

/// Runs both until the screen has gone or we let it go. One that can't be written to any more may
/// have said something before, so reading decides.
async fn either(
    writing: impl Future<Output = ()>,
    reading: impl Future<Output = ()>,
    open: oneshot::Receiver<()>,
) {
    let writing = async {
        writing.await;
        std::future::pending::<()>().await;
    };
    tokio::select! {
        () = writing => {}
        () = reading => {}
        _ = open => {}
    }
}

/// Takes the main process, which may come and go.
pub async fn mains(mut listener: Listener, came: mpsc::Sender<Came>) {
    loop {
        let (stream, _) = match listener.accept().await {
            Ok(next) => next,
            // Nobody else would listen again, and the main process comes back after updates.
            Err(_) => {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                continue;
            }
        };
        let (conn, (out, outbox)) = (number(), mpsc::channel(BEHIND));
        // With a place for it first, or a line of it could come before it.
        let Ok(place) = came.reserve().await else { break };
        let task = tokio::spawn(main(conn, stream, outbox, came.clone()));
        place.send(Came::Main(conn, Main { out, task }));
    }
}

async fn main(
    conn: u64,
    stream: Stream,
    mut outbox: mpsc::Receiver<Vec<u8>>,
    came: mpsc::Sender<Came>,
) {
    let (read, mut write) = stream.into_split();
    let writing = async move {
        while let Some(mut line) = outbox.recv().await {
            line.push(b'\n');
            if write.write_all(&line).await.is_err() {
                break;
            }
        }
    };
    let mut lines = BufReader::new(read).lines();
    let reading = async {
        while let Ok(Some(line)) = lines.next_line().await {
            if came.send(Came::FromMain(conn, line.into_bytes())).await.is_err() {
                break;
            }
        }
    };
    // Either end closes the connection, so a main process that we let go finds out.
    tokio::select! {
        () = writing => {}
        () = reading => {}
    }
    let _ = came.send(Came::MainGone(conn)).await;
}
