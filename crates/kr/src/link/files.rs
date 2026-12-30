// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Files that a phone sends to a session, and files that it takes from the machine.

use super::Link;
use super::phones::Caller;
use super::stream::failure;
use crate::really::away;
use crate::{paths, system};
use kr_net::iroh::endpoint::{RecvStream, SendStream};
use kr_net::send;
use kr_wire::{Failure, FileRef, Opened, Why};
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A long video is smaller.
const MAX_UPLOAD: u64 = 4 << 30;
const CHUNK: usize = 64 * 1024;

/// How many uploads are remembered. A phone tries again within moments.
const REMEMBERED: usize = 64;

/// The uploads that were saved lately, by phone and the upload's id.
#[derive(Default)]
pub struct Uploads(Mutex<VecDeque<(String, String, FileRef)>>);

impl Uploads {
    fn lock(&self) -> MutexGuard<'_, VecDeque<(String, String, FileRef)>> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn get(&self, phone: &str, id: &str) -> Option<FileRef> {
        let list = self.lock();
        list.iter().find(|(p, i, _)| p == phone && i == id).map(|(_, _, file)| file.clone())
    }

    /// Notes an upload that was saved. Gives the file that is kept: a try that was slow to end
    /// may have saved the same upload meanwhile.
    fn put(&self, phone: &str, id: &str, file: FileRef) -> FileRef {
        let mut list = self.lock();
        if let Some((_, _, first)) = list.iter().find(|(p, i, _)| p == phone && i == id) {
            return first.clone();
        }
        list.push_back((phone.to_owned(), id.to_owned(), file.clone()));
        if list.len() > REMEMBERED {
            list.pop_front();
        }
        file
    }
}

/// What a phone says about the file that follows.
pub struct Upload {
    pub session: String,
    pub name: String,
    pub size: u64,
    pub id: String,
}

pub async fn upload(
    link: &Link,
    caller: &Caller,
    upload: Upload,
    mut to: SendStream,
    mut from: RecvStream,
) {
    let Upload { session, name, size, id } = upload;
    let remember = !id.is_empty() && id.len() <= 64;
    let known = remember.then(|| link.inner.uploads.get(&caller.key, &id)).flatten();
    let opened = match known {
        // It arrived before, and the phone didn't hear so.
        Some(file) => {
            let _ = from.stop(0u32.into());
            Opened::Uploaded { file }
        }
        None => match save(link, &session, &name, size, &mut from).await {
            Ok(mut file) => {
                if remember {
                    let kept = link.inner.uploads.put(&caller.key, &id, file.clone());
                    if kept.path != file.path {
                        let _ = std::fs::remove_file(&file.path);
                        file = kept;
                    }
                }
                Opened::Uploaded { file }
            }
            Err(failure) => {
                let _ = from.stop(0u32.into());
                Opened::No { failure }
            }
        },
    };
    let _ = send(&mut to, &opened).await;
    let _ = to.finish();
}

async fn save(
    link: &Link,
    session: &str,
    name: &str,
    size: u64,
    from: &mut RecvStream,
) -> Result<FileRef, Failure> {
    // Only a session that runs here, so its id is safe in a path.
    if link.inner.hub.session(session).is_none() {
        return Err(failure(Why::Gone, "This session has ended."));
    }
    if size > MAX_UPLOAD {
        return Err(failure(Why::TooBig, "That file is too big to send."));
    }
    let cant = |error: io::Error| {
        tracing::warn!("an upload: {error}");
        failure(Why::Other, "The file couldn't be saved on this computer.")
    };
    let folder = session_folder(session).map_err(cant)?;
    // Written under another name, so that a main process that stops here leaves no half file under
    // the real one.
    let (part, file) = create(&folder, ".part").map_err(cant)?;
    let mut file = tokio::fs::File::from_std(file);
    let written = async {
        let mut left = size;
        let mut buf = vec![0; CHUNK];
        while left > 0 {
            let most = (CHUNK as u64).min(left) as usize;
            let Some(got) = from.read(&mut buf[..most]).await.map_err(io::Error::other)? else {
                return Err(io::Error::other("the phone stopped sending"));
            };
            file.write_all(&buf[..got]).await?;
            left -= got as u64;
        }
        file.flush().await
    };
    let path = match written.await {
        Ok(()) => keep(&folder, &safe_name(name), &part),
        Err(error) => Err(error),
    };
    // Half a file is worse than none.
    let _ = std::fs::remove_file(&part);
    let path = path.map_err(cant)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    Ok(FileRef { mime: mime(&name).into(), path: path.to_string_lossy().into_owned(), name, size })
}

/// Where the files of all sessions go: `/tmp/kalareach-<uid>`.
pub fn base() -> PathBuf {
    #[cfg(unix)]
    // SAFETY: getuid has no conditions.
    return PathBuf::from(format!("/tmp/kalareach-{}", unsafe { libc::getuid() }));
    #[cfg(windows)]
    std::env::temp_dir().join("kalareach")
}

/// `/tmp/kalareach-<uid>/<session>`, which only this person can open. When somebody else on this
/// computer has taken that name, a folder of our own in `~/.kalareach` instead.
pub fn session_folder(session: &str) -> io::Result<PathBuf> {
    let mut base = base();
    if let Err(error) = own_folder(&base) {
        tracing::warn!("{error}");
        base = paths::root().join("uploads");
        own_folder(&base)?;
    }
    let folder = base.join(session);
    own_folder(&folder)?;
    Ok(folder)
}

/// Makes a private folder, or checks that the one that is there is private. Somebody else on this
/// computer could have made it first.
fn own_folder(path: &Path) -> io::Result<()> {
    #[cfg_attr(windows, allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    match builder.create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let found = std::fs::symlink_metadata(path)?;
        // SAFETY: getuid has no conditions.
        let me = unsafe { libc::getuid() };
        if !found.is_dir() || found.uid() != me || found.mode() & 0o077 != 0 {
            return Err(io::Error::other(format!("{} isn't private", path.display())));
        }
    }
    Ok(())
}

/// The last part of the name, without anything that a path, a terminal or a shell reads as more than
/// text: a person may put it between quotes of their own.
fn safe_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String =
        last.chars().filter(|c| !c.is_control() && !"<>:\"|?*$`!".contains(*c)).collect();
    // Not hidden, and not taken for an option by a command.
    let hides = |c: char| c.is_whitespace() || c == '.' || c == '-';
    let clean = clean.trim_start_matches(hides).trim_end();
    let (stem, extension) = split(clean);
    let mut end = stem.len().min(100);
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    let stem = &stem[..end];
    if stem.is_empty() {
        format!("file{extension}")
    } else if cfg!(windows) && is_device(stem) {
        format!("_{stem}{extension}")
    } else {
        format!("{stem}{extension}")
    }
}

/// Windows takes these names for devices, whatever the folder.
fn is_device(stem: &str) -> bool {
    let stem = stem.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.ends_with(|c: char| c.is_ascii_digit()))
}

fn split(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(at) if at > 0 && name.len() - at <= 16 => name.split_at(at),
        _ => (name, ""),
    }
}

/// A new file, never one that is there.
fn create(folder: &Path, name: &str) -> io::Result<(PathBuf, File)> {
    under_a_free_name(folder, name, |path| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(path)
    })
}

/// Gives a written file its name. A link, because a rename would take the place of a file that is
/// there.
fn keep(folder: &Path, name: &str, written: &Path) -> io::Result<PathBuf> {
    under_a_free_name(folder, name, |path| std::fs::hard_link(written, path)).map(|(path, ())| path)
}

/// Does `make` for the first of `name`, `name-2` and so on that isn't taken.
fn under_a_free_name<T>(
    folder: &Path,
    name: &str,
    make: impl Fn(&Path) -> io::Result<T>,
) -> io::Result<(PathBuf, T)> {
    let (stem, extension) = split(name);
    for number in 1..1000 {
        let path = match number {
            1 => folder.join(name),
            _ => folder.join(format!("{stem}-{number}{extension}")),
        };
        match make(&path) {
            Ok(made) => return Ok((path, made)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other("too many files with that name"))
}

/// Any file that this person can read.
pub async fn download(path: &str, mut to: SendStream) {
    let path = path.to_owned();
    // On a Mac the person may first be asked, and nothing may wait for that here.
    let opened = system::aside(move || open(&path)).await.unwrap_or_else(|| {
        let why = if cfg!(target_os = "macos") {
            "The file didn't open. Your Mac may be asking there whether kr may open it."
        } else {
            "The file didn't open in time."
        };
        Err(failure(Why::NotNow, why))
    });
    let (file, info) = match opened {
        Ok(found) => found,
        Err(failure) => {
            let _ = send(&mut to, &Opened::No { failure }).await;
            let _ = to.finish();
            return;
        }
    };
    let mut left = info.size;
    if send(&mut to, &Opened::Sending { file: info }).await.is_err() {
        return;
    }
    let mut file = tokio::fs::File::from_std(file);
    let mut buf = vec![0; CHUNK];
    while left > 0 {
        let most = (CHUNK as u64).min(left) as usize;
        let got = file.read(&mut buf[..most]).await.unwrap_or(0);
        if got == 0 {
            // It got shorter while it was read, so the phone must not take it for whole.
            let _ = to.reset(1u32.into());
            return;
        }
        if to.write_all(&buf[..got]).await.is_err() {
            return;
        }
        left -= got as u64;
    }
    let _ = to.finish();
}

fn open(path: &str) -> Result<(File, FileRef), Failure> {
    let path = match path.strip_prefix("~/") {
        Some(rest) => paths::home().join(rest),
        None => PathBuf::from(path),
    };
    let gone = || failure(Why::Gone, "That file isn't there any more.");
    if !path.is_absolute() {
        return Err(gone());
    }
    if system::elsewhere(&path) {
        return Err(failure(Why::Other, "That file is on another computer."));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    // A pipe would otherwise hold the open until somebody writes into it.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        libc::O_NONBLOCK | libc::O_NOCTTY,
    );
    let folder = || {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        failure(Why::Other, &format!("This is a folder: {name}."))
    };
    let file = options.open(&path).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => gone(),
        // Windows opens no folder as a file, and says that access is denied.
        io::ErrorKind::PermissionDenied if path.is_dir() => folder(),
        io::ErrorKind::PermissionDenied => failure(Why::Other, "You can't read that file."),
        _ => failure(Why::Other, "That file can't be read."),
    })?;
    let found = file.metadata().map_err(|_| gone())?;
    if found.is_dir() {
        return Err(folder());
    }
    if !found.is_file() {
        return Err(failure(Why::Other, "That isn't a file that can be sent."));
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let mime = mime(&name).into();
    let path = path.to_string_lossy().into_owned();
    Ok((file, FileRef { path, name, size: found.len(), mime }))
}

/// How a phone sees a file of this computer. A file that is gone has no size.
pub fn file_ref(path: &str) -> FileRef {
    let name = Path::new(path).file_name().unwrap_or_default().to_string_lossy().into_owned();
    let found = (!away(Path::new(path))).then(|| std::fs::metadata(path));
    let size = found.and_then(Result::ok).map_or(0, |found| found.len());
    FileRef { mime: mime(&name).into(), path: path.to_owned(), name, size }
}

/// The kinds that a phone can show. Empty for the rest.
pub fn mime(name: &str) -> &'static str {
    let extension = name.rsplit_once('.').map(|(_, extension)| extension.to_ascii_lowercase());
    match extension.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("heic") => "image/heic",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        Some("html" | "htm") => "text/html",
        Some("md") => "text/markdown",
        Some("txt" | "log") => "text/plain",
        Some("json") => "application/json",
        Some("csv") => "text/csv",
        Some("mp4") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("zip") => "application/zip",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("m4a") => "audio/mp4",
        _ => "",
    }
}
