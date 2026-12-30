// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Files to and from a machine, with progress. A broken connection starts the file again.

use crate::session::{Attachment, TransferProgress};
use crate::shared::Shared;
use crate::store::{file_name, random_name};
use crate::trouble::Trouble;
use kr_net::iroh::endpoint::{Connection, RecvStream, SendStream};
use kr_net::{Frames, send};
use kr_wire::{FileRef, Open, Opened};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::{sleep, timeout};

const CHUNK: usize = 64 * 1024;
/// How long nothing may move before the connection counts as broken.
const STALL: Duration = Duration::from_secs(20);
/// How long to wait for the machine to be there.
const REACH: Duration = Duration::from_secs(30);
const TRIES: u32 = 5;
/// How often a try that waits looks how far the file is, and whether the person stopped it.
const TICK: Duration = Duration::from_millis(200);
/// Less than this out of the phone in [`STALL`], while the file is being written, is a line on
/// which it goes nowhere. A quiet connection sends a few hundred bytes in that time by itself.
const CRAWL: u64 = 8 * 1024;

enum Failed {
    /// Try again on a new connection.
    Broke,
    Final(Trouble),
}

/// Tells the app how far it is, not more often than it can draw.
struct Progress {
    listener: Arc<dyn TransferProgress>,
    told: Option<Instant>,
    stopped: bool,
}

impl Progress {
    fn new(listener: Arc<dyn TransferProgress>) -> Progress {
        Progress { listener, told: None, stopped: false }
    }

    /// False once the person has stopped it.
    fn at(&mut self, done: u64, total: u64) -> bool {
        let due =
            done == total || self.told.is_none_or(|t| t.elapsed() > Duration::from_millis(100));
        if !self.stopped && due {
            self.told = Some(Instant::now());
            self.stopped = !tokio::task::block_in_place(|| self.listener.progress(done, total));
        }
        !self.stopped
    }
}

/// One try's copy of a file on its way. However the try ends, the stream is taken back: what was
/// written would otherwise go on leaving the phone, beside the next try's.
struct Copy(SendStream);

impl Drop for Copy {
    fn drop(&mut self) {
        let _ = self.0.reset(0u32.into());
    }
}

/// How far a try has got. What is written to a stream waits in the phone, megabytes of it, so
/// only the connection's own count says what has left, and whether a slow line still moves.
struct Gone<'a> {
    connection: &'a Connection,
    before: u64,
    /// A count of the connection's and when it last moved.
    mark: (u64, Instant),
}

impl Gone<'_> {
    fn new(connection: &Connection) -> Gone<'_> {
        let mut gone = Gone { connection, before: 0, mark: (0, Instant::now()) };
        gone.before = gone.left();
        gone
    }

    /// What has left this phone on this connection since the try began, and wasn't lost.
    fn left(&self) -> u64 {
        let stats = self.connection.stats();
        stats.sent_bytes.saturating_sub(stats.lost_bytes).saturating_sub(self.before)
    }

    /// What has come from the machine, which says that it is there while the file goes.
    fn heard(&self) -> u64 {
        self.connection.stats().udp_rx.bytes
    }

    /// Whether `count` has not moved by `step` for [`STALL`].
    fn still(&mut self, count: u64, step: u64) -> bool {
        // It can fall, when the connection finds that something was lost after all.
        if count < self.mark.0 || count >= self.mark.0 + step {
            self.mark = (count, Instant::now());
        }
        self.mark.1.elapsed() > STALL
    }

    /// Tells the app how far the file is, one part in a hundred short of the whole until the
    /// machine says that it has it, and says whether to go on.
    fn tell(&self, progress: &mut Progress, written: u64, size: u64) -> Result<(), Failed> {
        if !progress.at(self.left().min(written).min(size * 99 / 100), size) {
            return Err(Failed::Final(Trouble::stopped()));
        }
        Ok(())
    }
}

async fn connection(
    shared: &Shared,
    machine: &str,
    progress: &mut Progress,
    total: u64,
) -> Result<Connection, Trouble> {
    shared.connection(machine, REACH, || !progress.at(0, total)).await
}

async fn open_stream(connection: &Connection) -> Result<(SendStream, RecvStream), Failed> {
    let opened = timeout(STALL, connection.open_bi()).await.map_err(|_| Failed::Broke)?;
    opened.map_err(|_| Failed::Broke)
}

/// Says what a stream is for. A machine may grant one and then take nothing.
async fn say(to: &mut SendStream, open: &Open) -> Result<(), Failed> {
    let said = timeout(STALL, send(to, open)).await.map_err(|_| Failed::Broke)?;
    said.map_err(|_| Failed::Broke)
}

/// Runs one try after another until one works or the person stops it.
macro_rules! tries {
    ($shared:expr, $machine:expr, $one:expr) => {{
        let mut tried = 0;
        loop {
            match $one.await {
                Ok(result) => break Ok(result),
                Err(Failed::Final(trouble)) => break Err(trouble),
                Err(Failed::Broke) => {
                    tried += 1;
                    if tried >= TRIES {
                        break Err(Trouble::unreachable(&$shared.model().name_of($machine)));
                    }
                    sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }};
}

pub(crate) async fn upload(
    shared: &Arc<Shared>,
    machine: &str,
    session: String,
    path: String,
    name: String,
    listener: Arc<dyn TransferProgress>,
) -> Result<Attachment, Trouble> {
    let size = tokio::fs::metadata(&path)
        .await
        .map_err(|_| Trouble::here("That file can't be read."))?
        .len();
    let mut progress = Progress::new(listener);
    // One file at a time to a computer: each bar then counts only its own, and none waits behind
    // all others.
    let turn = shared.turn(machine);
    let turn = turn.lock();
    tokio::pin!(turn);
    let _turn = loop {
        match timeout(TICK, &mut turn).await {
            Ok(turn) => break turn,
            Err(_) if !progress.at(0, size) => return Err(Trouble::stopped()),
            Err(_) => {}
        }
    };
    let open = Open::Upload { session, name: name.clone(), size, id: random_name() };
    let file =
        tries!(shared, machine, send_file(shared, machine, &open, &path, size, &mut progress))?;
    Ok(Attachment { name, file })
}

async fn send_file(
    shared: &Shared,
    machine: &str,
    open: &Open,
    path: &str,
    size: u64,
    progress: &mut Progress,
) -> Result<FileRef, Failed> {
    let connection = connection(shared, machine, progress, size).await.map_err(Failed::Final)?;
    let mut file = File::open(path)
        .await
        .map_err(|_| Failed::Final(Trouble::here("That file can't be read.")))?;
    let (to, from) = open_stream(&connection).await?;
    let mut to = Copy(to);
    // What is typed and what is tapped go first.
    let _ = to.0.set_priority(-1);
    say(&mut to.0, open).await?;
    let mut gone = Gone::new(&connection);
    let mut chunk = vec![0; CHUNK];
    let mut written = 0;
    'file: while written < size {
        let n = file
            .read(&mut chunk)
            .await
            .map_err(|_| Failed::Final(Trouble::here("That file can't be read.")))?;
        if n == 0 {
            return Err(Failed::Final(Trouble::here("The file changed while it was being sent.")));
        }
        let mut piece = &chunk[..n.min((size - written) as usize)];
        while !piece.is_empty() {
            match timeout(TICK, to.0.write(piece)).await {
                Ok(Ok(n)) => {
                    piece = &piece[n..];
                    written += n as u64;
                }
                // The machine may refuse early and say why: that answer is read below.
                Ok(Err(_)) => break 'file,
                Err(_) => {}
            }
            gone.tell(progress, written, size)?;
            if gone.still(gone.left(), CRAWL) {
                return Err(Failed::Broke);
            }
        }
    }
    // Stop may have been tapped since the bar was last drawn, and the file isn't whole yet.
    progress.told = None;
    gone.tell(progress, written, size)?;
    let _ = to.0.finish();
    // Much of it may still be on its way, for minutes on a slow line. The machine's answer is due
    // only once all of it has arrived; until then only a silent line is a reason to give up.
    let arrived = to.0.stopped();
    tokio::pin!(arrived);
    let mut from = Frames::new(from);
    let reply = from.next::<Opened>();
    tokio::pin!(reply);
    let mut due = None;
    let answer = loop {
        tokio::select! {
            answer = &mut reply => break answer,
            _ = &mut arrived, if due.is_none() => due = Some(Instant::now() + STALL),
            () = sleep(TICK) => {}
        }
        gone.tell(progress, written, size)?;
        let late = match due {
            Some(due) => Instant::now() > due,
            None => gone.still(gone.heard(), 1),
        };
        if late {
            return Err(Failed::Broke);
        }
    };
    match answer {
        // Stop may have been tapped just now.
        Ok(Some(Opened::Uploaded { file })) if progress.at(size, size) => Ok(file),
        Ok(Some(Opened::Uploaded { .. })) => Err(Failed::Final(Trouble::stopped())),
        Ok(Some(Opened::No { failure })) => Err(Failed::Final(failure.into())),
        _ => Err(Failed::Broke),
    }
}

pub(crate) async fn download(
    shared: &Arc<Shared>,
    machine: &str,
    path: String,
    listener: Arc<dyn TransferProgress>,
) -> Result<String, Trouble> {
    let mut progress = Progress::new(listener);
    let folder = shared
        .folder
        .fresh("downloads")
        .map_err(|_| Trouble::here("This phone has no room for the file."))?;
    let to = folder.join(file_name(&path));
    // Nothing half is left behind, also when the app stops waiting.
    let mut half = Half(Some(folder));
    tries!(shared, machine, fetch_file(shared, machine, &path, &to, &mut progress))?;
    half.0 = None;
    Ok(to.to_string_lossy().into_owned())
}

/// A download's folder, until the file is whole.
struct Half(Option<PathBuf>);

impl Drop for Half {
    fn drop(&mut self) {
        if let Some(folder) = self.0.take() {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}

async fn fetch_file(
    shared: &Shared,
    machine: &str,
    path: &str,
    to: &Path,
    progress: &mut Progress,
) -> Result<(), Failed> {
    let full = || Failed::Final(Trouble::here("This phone has no room for the file."));
    let connection = connection(shared, machine, progress, 0).await.map_err(Failed::Final)?;
    let (mut ask, from) = open_stream(&connection).await?;
    say(&mut ask, &Open::Download { path: path.to_owned() }).await?;
    let _ = ask.finish();
    let mut from = Frames::new(from);
    let size = match timeout(STALL, from.next::<Opened>()).await {
        Ok(Ok(Some(Opened::Sending { file }))) => file.size,
        Ok(Ok(Some(Opened::No { failure }))) => return Err(Failed::Final(failure.into())),
        _ => return Err(Failed::Broke),
    };
    let mut from = from.into_stream();
    let part = to.with_extension("part");
    let mut file = File::create(&part).await.map_err(|_| full())?;
    let mut chunk = vec![0; CHUNK];
    let mut done = 0;
    loop {
        match timeout(STALL, from.read(&mut chunk)).await {
            Ok(Ok(Some(n))) => {
                done += n as u64;
                if done > size {
                    let text = "The computer sent more than the file's size.";
                    return Err(Failed::Final(Trouble::here(text)));
                }
                file.write_all(&chunk[..n]).await.map_err(|_| full())?;
            }
            Ok(Ok(None)) => break,
            _ => return Err(Failed::Broke),
        }
        if !progress.at(done, size) {
            let _ = from.stop(0u32.into());
            return Err(Failed::Final(Trouble::stopped()));
        }
    }
    if done < size {
        return Err(Failed::Broke);
    }
    file.flush().await.map_err(|_| full())?;
    tokio::fs::rename(&part, to).await.map_err(|_| full())
}
