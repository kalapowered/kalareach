// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What goes on: a file that grows, the output of a program, a connection. The plugin takes from a
//! stream when it wants more, so one that is slow slows down only itself.
//!
//! Bytes wait in `waiting.rs` until they are handed over. A request that is given up has therefore
//! taken nothing, and the next one goes on where the last one ended.

use crate::api::{Error, Piece};
use crate::files::{Failed, failed};
use crate::life::Lasts;
use crate::mail::Asked;
use crate::processes::Running;
use crate::waiting::Waiting;
use std::fs::{File, Metadata};
use std::future::pending;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep, timeout};

/// The most that is read from a file in one go.
const MOST: usize = 16 << 20;
/// What is read from a program or a connection in one go.
const CHUNK: usize = 64 * 1024;
/// Nothing is looked at more often.
const OFTEN: Duration = Duration::from_millis(20);
/// What has come already is there in this time.
const NOW: Duration = Duration::from_millis(10);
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
        while !lock(&self.waiting).enough(lines) {
            let came = source.more(&self.waiting, most.clamp(CHUNK, MOST), now).await;
            if now && !came {
                return;
            }
        }
    }

    /// What has come, at most so many bytes, or whole lines: then a line that is longer than that
    /// comes alone.
    pub(crate) fn take(&self, most: usize, lines: bool) -> (Piece, Vec<u8>) {
        lock(&self.waiting).take(most.max(1), lines)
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
    let all = async {
        while let Some((bytes, asked, lasts)) = queue.recv().await {
            match send(&mut to, &bytes, &lasts).await {
                Ok(()) => asked.done(),
                Err((error, words)) => {
                    let broken = error != Error::NotSent;
                    asked.failed(error, words);
                    if broken {
                        return;
                    }
                }
            }
        }
    };
    let late = async {
        let _ = closed.await;
        sleep(LAST).await;
    };
    tokio::select! {
        () = all => {}
        () = late => {}
    }
}

/// Sends all of it. While the other side takes nothing, it looks whether what this is for still
/// lasts. Once a byte has gone, the rest has to follow.
async fn send(to: &mut Writes, bytes: &[u8], lasts: &Lasts) -> Result<(), Failed> {
    let mut sent = 0;
    while sent < bytes.len() {
        let some = if sent > 0 {
            to.write(&bytes[sent..]).await
        } else if lasts() {
            match timeout(LOOKS, to.write(bytes)).await {
                Ok(some) => some,
                Err(_) => continue,
            }
        } else {
            return Err((Error::NotSent, OVER.into()));
        };
        match some {
            Ok(some @ 1..) => sent += some,
            Ok(_) if sent == 0 => return Err((Error::Gone, "the other side is closed".into())),
            Err(why) if sent == 0 => return Err(failed(&why)),
            Ok(_) | Err(_) => return Err((Error::Unsure, "only a part of it was sent".into())),
        }
    }
    to.flush().await.map_err(|why| (Error::Unsure, why.to_string()))
}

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
        if let Some(exit) = ended {
            waiting.end(exit);
        }
        true
    }

    /// The next bytes, or the end and perhaps an exit code.
    async fn read(&mut self, chunk: &mut Vec<u8>) -> Option<Option<i32>> {
        match self {
            Source::Reads(reads) => {
                chunk.reserve(CHUNK);
                let some = matches!(reads.read_buf(chunk).await, Ok(1..));
                (!some).then_some(None)
            }
            Source::Running(running) => running.more(chunk).await,
            Source::Http(answer, _) => match answer.chunk().await {
                Ok(Some(bytes)) => {
                    *chunk = bytes.into();
                    None
                }
                Ok(None) | Err(_) => Some(None),
            },
            Source::Grows(_) => pending().await,
        }
    }
}

fn lock(waiting: &Mutex<Waiting>) -> MutexGuard<'_, Waiting> {
    waiting.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A file that something else adds to.
pub(crate) struct Grows {
    path: PathBuf,
    from: u64,
    every: Duration,
    cut: Option<u32>,
    /// When it was made. Another time means another file under this name.
    made: Option<SystemTime>,
}

impl Grows {
    pub fn new(path: PathBuf, from: u64, every: u32, cut: Option<u32>) -> Grows {
        let every = Duration::from_millis(u64::from(every)).max(OFTEN);
        Grows { path, from, every, cut, made: None }
    }

    async fn more(&mut self, to: &Mutex<Waiting>, most: usize, now: bool) -> bool {
        loop {
            let place = lock(to).end_place();
            let (path, made) = (self.path.clone(), self.made);
            let looked = tokio::task::spawn_blocking(move || grown(&path, made, place, most));
            let grown = match looked.await {
                Ok(grown) => grown.unwrap_or_default(), // it isn't there yet
                // The runtime ends.
                Err(_) => return pending().await,
            };
            self.made = grown.made.or(self.made);
            match grown {
                Grown { anew: false, bytes, .. } if bytes.is_empty() => {
                    if now {
                        return false;
                    }
                    sleep(self.every).await;
                }
                grown => {
                    let mut waiting = lock(to);
                    if grown.anew {
                        waiting.anew();
                    }
                    waiting.add(&grown.bytes);
                    return true;
                }
            }
        }
    }
}

#[derive(Default)]
struct Grown {
    /// None: there is nothing new.
    bytes: Vec<u8>,
    made: Option<SystemTime>,
    anew: bool,
}

fn grown(path: &Path, made: Option<SystemTime>, place: u64, most: usize) -> io::Result<Grown> {
    let anew = |about: &Metadata| {
        let now = about.created().ok();
        about.len() < place || made.is_some() && now.is_some() && made != now
    };
    let about = std::fs::metadata(path)?;
    if !about.is_file() || about.len() == place && !anew(&about) {
        return Ok(Grown { made: about.created().ok(), ..Grown::default() });
    }
    let mut file = File::open(path)?;
    // Another one can have taken its name just now.
    let about = file.metadata()?;
    let anew = anew(&about);
    let from = if anew { 0 } else { place };
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::with_capacity(about.len().saturating_sub(from).min(most as u64) as usize);
    file.take(most as u64).read_to_end(&mut bytes)?;
    Ok(Grown { bytes, made: about.created().ok(), anew })
}
