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
    let (mut to, from) = open_stream(&connection).await?;
    say(&mut to, open).await?;
    let mut chunk = vec![0; CHUNK];
    let mut sent = 0;
    while sent < size {
        let n = file
            .read(&mut chunk)
            .await
            .map_err(|_| Failed::Final(Trouble::here("That file can't be read.")))?;
        if n == 0 {
            return Err(Failed::Final(Trouble::here("The file changed while it was being sent.")));
        }
        let n = n.min((size - sent) as usize);
        // The machine may refuse early and say why: that answer is read below.
        match timeout(STALL, to.write_all(&chunk[..n])).await {
            Ok(Ok(())) => sent += n as u64,
            Ok(Err(_)) => break,
            Err(_) => return Err(Failed::Broke),
        }
        if !progress.at(sent, size) {
            let _ = to.reset(0u32.into());
            return Err(Failed::Final(Trouble::stopped()));
        }
    }
    let _ = to.finish();
    let mut from = Frames::new(from);
    match timeout(STALL, from.next::<Opened>()).await {
        Ok(Ok(Some(Opened::Uploaded { file }))) => Ok(file),
        Ok(Ok(Some(Opened::No { failure }))) => Err(Failed::Final(failure.into())),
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
