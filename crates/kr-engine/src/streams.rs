// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What goes on: a file that grows, the output of a program, a connection. The plugin takes from a
//! stream when it wants more, so one that is slow slows down only itself.
//!
//! Bytes wait here until they are handed over. A request that is given up has therefore taken
//! nothing, and the next one goes on where the last one ended.

use crate::api::Piece;
use crate::cut;
use crate::processes::Running;
use std::fs::File;
use std::future::pending;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

/// A longer line is passed over, so that one line can't fill the memory.
const LONGEST: usize = 64 << 20;
/// The most that comes at once.
const MOST: usize = 16 << 20;
/// What is read from a program or a connection in one go.
const CHUNK: usize = 64 * 1024;
/// Nothing is looked at more often.
const OFTEN: Duration = Duration::from_millis(20);

pub type Reads = Box<dyn AsyncRead + Send + Unpin>;
pub type Writes = Box<dyn AsyncWrite + Send + Unpin>;

/// Something to take from, and perhaps to write to.
pub struct Stream {
    waiting: Mutex<Waiting>,
    source: tokio::sync::Mutex<Source>,
    /// Bytes for the other side, and what to do once it has them.
    writes: Option<mpsc::UnboundedSender<(Vec<u8>, Written)>>,
    writer: Option<AbortHandle>,
}

type Written = Box<dyn FnOnce(io::Result<()>) + Send>;

/// Where the bytes come from.
pub(crate) enum Source {
    Reads(Reads),
    Running(Running),
    Grows(Grows),
    Http(reqwest::Response),
}

/// What has come and wasn't taken yet.
#[derive(Default)]
struct Waiting {
    bytes: Vec<u8>,
    /// The place of the first of them.
    at: u64,
    /// So many of them have no end of a line.
    without: usize,
    /// The rest of a line that is too long is thrown away.
    skips: bool,
    again: bool,
    over: bool,
    exit: Option<i32>,
    /// Strings in a line of JSON are cut here.
    cut: Option<usize>,
}

impl Stream {
    /// A connection. Has to be called where tokio runs.
    pub fn new(reads: Reads, writes: Option<Writes>) -> Stream {
        Stream::of(Source::Reads(reads), writes)
    }

    pub(crate) fn of(source: Source, writes: Option<Writes>) -> Stream {
        let mut waiting = Waiting::default();
        if let Source::Grows(file) = &source {
            waiting.at = file.from;
            waiting.cut = file.cut;
        }
        let writer = writes.map(|writes| {
            let (sender, queue) = mpsc::unbounded_channel();
            (sender, tokio::spawn(write(writes, queue)).abort_handle())
        });
        let (writes, writer) = writer.unzip();
        let (waiting, source) = (Mutex::new(waiting), tokio::sync::Mutex::new(source));
        Stream { waiting, source, writes, writer }
    }

    /// Returns once there is something to take. Nothing is lost when this is dropped.
    pub(crate) async fn ready(&self, most: usize, lines: bool) {
        let mut source = self.source.lock().await;
        while !lock(&self.waiting).enough(lines) {
            source.more(&self.waiting, most.min(MOST)).await;
        }
    }

    /// What has come, at most so many bytes, or whole lines: then a line that is longer than that
    /// comes alone.
    pub(crate) fn take(&self, most: usize, lines: bool) -> (Piece, Vec<u8>) {
        lock(&self.waiting).take(most.clamp(1, MOST), lines)
    }

    /// Sends bytes to the other side, after all that was sent before.
    pub(crate) fn tell(&self, bytes: Vec<u8>, written: Written) {
        let Some(writes) = &self.writes else {
            return written(Err(io::ErrorKind::Unsupported.into()));
        };
        if let Err(mpsc::error::SendError((_, written))) = writes.send((bytes, written)) {
            written(Err(io::ErrorKind::BrokenPipe.into()));
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if let Some(writer) = &self.writer {
            writer.abort();
        }
    }
}

async fn write(mut to: Writes, mut queue: mpsc::UnboundedReceiver<(Vec<u8>, Written)>) {
    while let Some((bytes, written)) = queue.recv().await {
        let done = async {
            to.write_all(&bytes).await?;
            to.flush().await
        };
        written(done.await);
    }
}

impl Waiting {
    fn enough(&self, lines: bool) -> bool {
        self.over || self.again && self.bytes.is_empty() || self.bytes.len() > self.needs(lines)
    }

    /// More than so many bytes are something to take.
    fn needs(&self, lines: bool) -> usize {
        if lines { self.without } else { 0 }
    }

    fn add(&mut self, mut bytes: &[u8]) {
        if self.skips {
            let end = bytes.iter().position(|&byte| byte == b'\n');
            let gone = end.map_or(bytes.len(), |end| end + 1);
            self.skips = end.is_none();
            self.at += gone as u64;
            bytes = &bytes[gone..];
        }
        // Everything before was looked at already.
        if self.without == self.bytes.len() {
            let line = bytes.iter().position(|&byte| byte == b'\n');
            self.without += line.unwrap_or(bytes.len());
        }
        self.bytes.extend_from_slice(bytes);
        if self.without > LONGEST {
            self.skips = self.without == self.bytes.len();
            let gone = if self.skips { self.without } else { self.without + 1 };
            self.drop(gone);
        }
    }

    /// Forgets the first bytes, up to the end of a line or all of them.
    fn drop(&mut self, bytes: usize) {
        self.bytes.drain(..bytes);
        self.at += bytes as u64;
        let line = self.bytes.iter().position(|&byte| byte == b'\n');
        self.without = line.unwrap_or(self.bytes.len());
    }

    fn take(&mut self, most: usize, lines: bool) -> (Piece, Vec<u8>) {
        let mut piece = Piece { at: self.at, again: self.again, ..Piece::default() };
        self.again = false;
        let mut bytes = Vec::new();
        let mut taken = 0;
        if !lines {
            taken = self.bytes.len().min(most);
            bytes.extend_from_slice(&self.bytes[..taken]);
        }
        while lines && taken < self.bytes.len() {
            let rest = &self.bytes[taken..];
            let end = rest.iter().position(|&byte| byte == b'\n').map(|end| end + 1);
            // The last line of all needs no end.
            let Some(end) = end.or(self.over.then_some(rest.len())) else { break };
            let before = bytes.len();
            match self.cut {
                Some(cut) => cut::strings(&rest[..end], cut, &mut bytes),
                None => bytes.extend_from_slice(&rest[..end]),
            }
            if before > 0 && bytes.len() > most {
                bytes.truncate(before);
                break;
            }
            if self.cut.is_some() {
                piece.starts.push(self.at + taken as u64);
            }
            taken += end;
        }
        self.drop(taken);
        piece.over = self.over && self.bytes.is_empty();
        piece.exit = self.exit.filter(|_| piece.over);
        (piece, bytes)
    }
}

impl Source {
    /// Waits for something and adds it to what waits. Dropping this loses nothing.
    async fn more(&mut self, to: &Mutex<Waiting>, most: usize) {
        let mut chunk = Vec::new();
        let (mut over, mut exit) = (false, None);
        match self {
            Source::Reads(reads) => {
                chunk.reserve(CHUNK);
                over = !matches!(reads.read_buf(&mut chunk).await, Ok(1..));
            }
            Source::Running(running) => match running.more(&mut chunk).await {
                Some(ended) => (over, exit) = (true, ended),
                None => over = false,
            },
            Source::Http(answer) => match answer.chunk().await {
                Ok(Some(bytes)) => chunk = bytes.into(),
                Ok(None) | Err(_) => over = true,
            },
            Source::Grows(file) => return file.more(to, most).await,
        }
        let mut waiting = lock(to);
        waiting.add(&chunk);
        waiting.over = over;
        waiting.exit = exit;
    }
}

fn lock(waiting: &Mutex<Waiting>) -> MutexGuard<'_, Waiting> {
    waiting.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A file that something else adds to.
pub(crate) struct Grows {
    pub path: PathBuf,
    pub from: u64,
    pub every: Duration,
    pub cut: Option<usize>,
    /// When it was made. Another time means another file under this name.
    made: Option<SystemTime>,
}

impl Grows {
    pub fn new(path: PathBuf, from: u64, every: u32, cut: Option<u32>) -> Grows {
        let every = Duration::from_millis(u64::from(every)).max(OFTEN);
        Grows { path, from, every, cut: cut.map(|cut| cut as usize), made: None }
    }

    async fn more(&mut self, to: &Mutex<Waiting>, most: usize) {
        loop {
            let place = {
                let waiting = lock(to);
                waiting.at + waiting.bytes.len() as u64
            };
            let (path, made) = (self.path.clone(), self.made);
            let looked = tokio::task::spawn_blocking(move || grown(&path, made, place, most));
            match looked.await {
                Ok(Ok(Some(grown))) => {
                    let mut waiting = lock(to);
                    self.made = grown.made;
                    if grown.anew {
                        let cut = waiting.cut;
                        *waiting = Waiting { again: true, cut, ..Waiting::default() };
                    }
                    waiting.add(&grown.bytes);
                    return;
                }
                // The runtime ends.
                Err(_) => return pending().await,
                // It isn't there yet, or there is nothing new.
                Ok(Ok(None) | Err(_)) => tokio::time::sleep(self.every).await,
            }
        }
    }
}

struct Grown {
    bytes: Vec<u8>,
    made: Option<SystemTime>,
    anew: bool,
}

fn grown(
    path: &PathBuf,
    made: Option<SystemTime>,
    place: u64,
    most: usize,
) -> io::Result<Option<Grown>> {
    let about = std::fs::metadata(path)?;
    let now = about.created().ok();
    let anew = about.len() < place || made.is_some() && now.is_some() && made != now;
    let from = if anew { 0 } else { place };
    if !about.is_file() || about.len() == from && !anew {
        return Ok(None);
    }
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::with_capacity((about.len() - from).min(most as u64) as usize);
    file.take(most as u64).read_to_end(&mut bytes)?;
    Ok(Some(Grown { bytes, made: now, anew }))
}
