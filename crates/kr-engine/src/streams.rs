// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What goes on: a file that grows, the output of a program, a connection. The plugin takes from a
//! stream when it wants more, so one that is slow slows down only itself.
//!
//! Bytes wait in `waiting.rs` until they are handed over. A request that is given up has therefore
//! taken nothing, and the next one goes on where the last one ended.

use crate::api::{Error, Piece};
use crate::files::{Failed, failed};
use crate::grows::Grows;
use crate::life::Lasts;
use crate::mail::Asked;
use crate::processes::Running;
use crate::waiting::Waiting;
use std::future::{pending, poll_fn};
use std::pin::{Pin, pin};
use std::sync::{Mutex, MutexGuard};
use std::task::Poll;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep, timeout};

/// The most that is read from a file in one go.
const MOST: usize = 16 << 20;
/// What is read from a program or a connection in one go.
const CHUNK: usize = 64 * 1024;
/// What has come already is there in this time.
const NOW: Duration = Duration::from_millis(10);
/// All of it that is taken together: a program that never ends a line could go on for ever.
const ALL: Duration = Duration::from_millis(250);
/// While nothing can be sent, it looks so often whether it is still wanted.
const LOOKS: Duration = Duration::from_millis(100);
/// What was sent before a stream was closed is given this long to arrive.
const LAST: Duration = Duration::from_secs(2);

/// Why something wasn't sent.
pub const OVER: &str = "what it was for is over";

pub type Reads = Box<dyn AsyncRead + Send + Unpin>;
pub type Writes = Box<dyn AsyncWrite + Send + Unpin>;

/// Something to take from, and perhaps to write to.
pub struct Stream {
    waiting: Mutex<Waiting>,
    source: tokio::sync::Mutex<Source>,
    writes: Option<Writer>,
}

/// The way to the other side.
struct Writer {
    queue: mpsc::UnboundedSender<Told>,
    /// Dropped with it, which tells the task that the stream is closed.
    _open: oneshot::Sender<()>,
}

/// Bytes, who wants to hear that they are gone, and what they are for.
type Told = (Vec<u8>, Asked, Lasts);

/// Where the bytes come from.
pub(crate) enum Source {
    Reads(Reads),
    Running(Box<Running>),
    Grows(Grows),
    /// And where its strings are cut.
    Http(reqwest::Response, Option<u32>),
}

impl Stream {
    /// A connection. Has to be called where tokio runs.
    pub fn new(reads: Reads, writes: Option<Writes>) -> Stream {
        Stream::of(Source::Reads(reads), writes)
    }

    pub(crate) fn of(source: Source, writes: Option<Writes>) -> Stream {
        let waiting = match &source {
            Source::Grows(file) => Waiting::new(file.from, file.cut),
            Source::Http(_, cut) => Waiting::new(0, *cut),
            Source::Reads(_) | Source::Running(_) => Waiting::new(0, None),
        };
        let writes = writes.map(|writes| {
            let (queue, bytes) = mpsc::unbounded_channel();
            let (open, closed) = oneshot::channel();
            tokio::spawn(write(writes, bytes, closed));
            Writer { queue, _open: open }
        });
        Stream { waiting: Mutex::new(waiting), source: tokio::sync::Mutex::new(source), writes }
    }

    /// No line that is longer than this comes.
    pub(crate) fn longest(&self, bytes: usize) {
        lock(&self.waiting).longest = bytes;
    }

    /// Returns once there is something to take, or for `now` when it has looked. Nothing is lost
    /// when this is dropped.
    pub(crate) async fn ready(&self, most: usize, lines: bool, now: bool) {
        let mut source = self.source.lock().await;
        let began = Instant::now();
        while !lock(&self.waiting).enough(lines) {
            let came = source.more(&self.waiting, most.clamp(CHUNK, MOST), now).await;
            if now && (!came || began.elapsed() > ALL) {
                return;
            }
        }
    }

    /// What has come, at most so many bytes, or whole lines: then a line that is longer than that
    /// comes alone. Fails if the stream broke and all that came before is taken.
    pub(crate) fn take(&self, most: usize, lines: bool) -> Result<(Piece, Vec<u8>), Failed> {
        lock(&self.waiting).take(most, lines)
    }

    /// Sends bytes to the other side, after all that was sent before, and only if what they are for
    /// still lasts then.
    pub(crate) fn tell(&self, bytes: Vec<u8>, asked: Asked, lasts: Lasts) {
        match &self.writes {
            // If the other side is gone, `asked` is dropped, and that is its answer.
            Some(writer) => drop(writer.queue.send((bytes, asked, lasts))),
            None => asked.failed(Error::NotAllowed, "nothing can be sent there"),
        }
    }
}

async fn write(
    mut to: Writes,
    mut queue: mpsc::UnboundedReceiver<Told>,
    closed: oneshot::Receiver<()>,
) {
    let mut late = pin!(async {
        let _ = closed.await;
        sleep(LAST).await;
    });
    while let Some((bytes, asked, lasts)) = queue.recv().await {
        let mut sent = 0;
        let done = tokio::select! {
            biased;
            done = send(&mut to, &bytes, &lasts, &mut sent) => done,
            () = &mut late => Err((Error::Gone, "the stream is closed".into())),
        };
        match done {
            Ok(()) => asked.done(),
            Err((error, words)) if sent == 0 => {
                let over = error == Error::NotSent;
                asked.failed(error, words);
                if !over {
                    return;
                }
            }
            // The other side may have done something with what it has.
            Err((_, words)) => {
                return asked
                    .failed(Error::Unsure, format!("perhaps only a part of it arrived: {words}"));
            }
        }
    }
}

/// Sends all of it, and counts what has gone. Until the first byte has gone it asks whether what
/// this is for still lasts, before each time that it tries and also while the other side takes
/// nothing. After that the rest has to follow.
async fn send(
    to: &mut Writes,
    bytes: &[u8],
    lasts: &Lasts,
    sent: &mut usize,
) -> Result<(), Failed> {
    while *sent < bytes.len() {
        let some = if *sent > 0 {
            to.write(&bytes[*sent..]).await
        } else {
            let first = poll_fn(|cx| match lasts() {
                true => Pin::new(&mut *to).poll_write(cx, bytes).map(Some),
                false => Poll::Ready(None),
            });
            match timeout(LOOKS, first).await {
                Ok(Some(some)) => some,
                Ok(None) => return Err((Error::NotSent, OVER.into())),
                Err(_) => continue,
            }
        };
        match some {
            Ok(some @ 1..) => *sent += some,
            Ok(_) => return Err((Error::Gone, "the other side is closed".into())),
            Err(why) => return Err(failed(&why)),
        }
    }
    to.flush().await.map_err(|why| failed(&why))
}

/// How a stream ended: the exit code, if anybody knows one, or what broke it.
type End = Result<Option<i32>, Failed>;

impl Source {
    /// Waits for something and adds it to what waits. False: nothing had come yet, and it wanted
    /// what is there `now`. Dropping this loses nothing.
    async fn more(&mut self, to: &Mutex<Waiting>, most: usize, now: bool) -> bool {
        if let Source::Grows(file) = self {
            return file.more(to, most, now).await;
        }
        let mut chunk = Vec::new();
        let read = self.read(&mut chunk);
        let ended = if now {
            match timeout(NOW, read).await {
                Ok(ended) => ended,
                Err(_) => return false,
            }
        } else {
            read.await
        };
        let mut waiting = lock(to);
        waiting.add(&chunk);
        match ended {
            Some(Ok(exit)) => waiting.end(exit),
            Some(Err(why)) => waiting.breaks(why),
            None => {}
        }
        true
    }

    /// The next bytes, or the end.
    async fn read(&mut self, chunk: &mut Vec<u8>) -> Option<End> {
        match self {
            Source::Reads(reads) => {
                chunk.reserve(CHUNK);
                let some = matches!(reads.read_buf(chunk).await, Ok(1..));
                (!some).then_some(Ok(None))
            }
            Source::Running(running) => running.more(chunk).await.map(Ok),
            Source::Http(answer, _) => match answer.chunk().await {
                Ok(Some(bytes)) => {
                    *chunk = bytes.into();
                    None
                }
                Ok(None) => Some(Ok(None)),
                Err(why) => Some(Err((Error::Gone, why.to_string()))),
            },
            Source::Grows(_) => pending().await,
        }
    }
}

fn lock(waiting: &Mutex<Waiting>) -> MutexGuard<'_, Waiting> {
    waiting.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}
