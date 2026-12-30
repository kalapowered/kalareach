// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Files for a plugin: those that it may read, and a folder of its own to write in.

use crate::api::{Error, FileInfo, Millis, OWN_BYTES, OWN_FILES, Reply, is_file_name};
use crate::http::Local;
use crate::processes::Program;
use std::ffi::OsStr;
use std::fs::{File, Metadata};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The most that one request reads. A line of a transcript can have a picture in it.
const MOST: u64 = 64 << 20;
/// No folder that is looked at has more.
const ENTRIES: usize = 50_000;

/// What an instance may reach. The host works it out from its manifest, its process and its
/// session.
#[derive(Clone)]
pub struct May {
    pub read: Readable,
    /// The folder that it writes in.
    pub own: PathBuf,
    /// Whether a path leads to another computer, also through a link: even to look there would hand
    /// that one the person's login.
    pub elsewhere: fn(&Path) -> bool,
    /// Its own program, if it may start that again.
    pub run: Option<Program>,
    /// What its program serves on this computer.
    pub http: Option<Local>,
}

/// An error that a plugin is told, with words for a log.
pub type Failed = (Error, String);

pub fn failed(why: &io::Error) -> Failed {
    let error = match why.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => Error::NotFound,
        io::ErrorKind::TimedOut => Error::TimedOut,
        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset => Error::Gone,
        _ => Error::Failed,
    };
    (error, why.to_string())
}

/// Files, and folders with all that is in them. In full, and they need not be there. The host can add
/// to them while an instance runs, and the instance has them from then on.
#[derive(Clone, Default)]
pub struct Readable(Arc<RwLock<Vec<PathBuf>>>);

impl Readable {
    pub fn add(&self, more: Vec<PathBuf>) {
        let mut all = self.0.write().unwrap_or_else(|poisoned| poisoned.into_inner());
        for one in more {
            if !all.contains(&one) {
                all.push(one);
            }
        }
    }

    fn all(&self) -> Vec<PathBuf> {
        self.0.read().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }
}

impl From<Vec<PathBuf>> for Readable {
    fn from(all: Vec<PathBuf>) -> Readable {
        Readable(Arc::new(RwLock::new(all)))
    }
}

impl May {
    /// The path, if it may be read. A link that somebody made in one of the folders is followed,
    /// as the program itself does: people keep their settings elsewhere that way. The plugin can
    /// make none.
    pub fn read(&self, path: &str) -> Result<PathBuf, Failed> {
        let refused = || (Error::NotAllowed, format!("{path} isn't for this plugin"));
        let asked = Path::new(path);
        let odd = |part| matches!(part, Component::ParentDir | Component::CurDir);
        if !asked.is_absolute() || path.contains('\0') || asked.components().any(odd) {
            return Err(refused());
        }
        if (self.elsewhere)(asked) {
            return Err((Error::NotAllowed, format!("{path} is on another computer")));
        }
        let read = self.read.all();
        let mut roots = read.iter().chain([&self.own]);
        if roots.clone().any(|root| asked.starts_with(root)) {
            return Ok(asked.to_owned());
        }
        // The same folder under another name: `/tmp` on a Mac, or other capitals on Windows.
        let real = asked.canonicalize().map_err(|_| refused())?;
        let inside = |root: &PathBuf| root.canonicalize().is_ok_and(|root| real.starts_with(root));
        if roots.any(inside) { Ok(simple(&real)) } else { Err(refused()) }
    }
}

/// Opens an ordinary file. Anything else could block or never end.
fn open(path: &Path) -> io::Result<(File, Metadata)> {
    if !std::fs::metadata(path)?.is_file() {
        return Err(io::Error::other("it isn't a file"));
    }
    let file = File::open(path)?;
    let about = file.metadata()?;
    Ok((file, about))
}

/// A part of a file, and how long the whole is.
pub fn read(path: &Path, from: u64, most: u64) -> io::Result<(Vec<u8>, Reply)> {
    let (mut file, about) = open(path)?;
    let size = about.len();
    let length = size.saturating_sub(from).min(most).min(MOST);
    let mut bytes = Vec::with_capacity(length as usize);
    if length > 0 {
        file.seek(SeekFrom::Start(from))?;
        file.take(length).read_to_end(&mut bytes)?;
    }
    Ok((bytes, Reply::Bytes { size }))
}

/// How much room the answer of [`read`] can need.
pub fn length(path: &Path, from: u64, most: u64) -> u64 {
    let size = std::fs::metadata(path).map(|about| about.len()).unwrap_or(0);
    size.saturating_sub(from).min(most).min(MOST)
}

/// Where the line begins that is so many before the one that holds the byte at `at`.
pub fn line_before(path: &Path, at: u64, lines: u32) -> io::Result<u64> {
    let (mut file, about) = open(path)?;
    let mut chunk = vec![0; 64 * 1024];
    let (mut end, mut left) = (at.min(about.len()), u64::from(lines) + 1);
    while end > 0 {
        let start = end.saturating_sub(chunk.len() as u64);
        let part = &mut chunk[..(end - start) as usize];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(part)?;
        for (place, _) in part.iter().enumerate().rev().filter(|(_, byte)| **byte == b'\n') {
            left -= 1;
            if left == 0 {
                return Ok(start + place as u64 + 1);
            }
        }
        end = start;
    }
    Ok(end)
}

fn info(path: &Path, about: &Metadata) -> FileInfo {
    let name = path.file_name().unwrap_or(path.as_os_str());
    FileInfo {
        name: name.to_string_lossy().into_owned(),
        path: path.to_string_lossy().into_owned(),
        size: about.len(),
        changed: about.modified().map(millis).unwrap_or(0),
        folder: about.is_dir(),
    }
}

fn millis(time: SystemTime) -> Millis {
    time.duration_since(UNIX_EPOCH).map(|since| since.as_millis() as Millis).unwrap_or(0)
}

/// None if there is nothing.
pub fn look(path: &Path) -> io::Result<Reply> {
    let found = std::fs::metadata(path).and_then(|about| {
        // The name as it was asked for, and the path with links followed.
        let real = info(&simple(&path.canonicalize()?), &about);
        Ok(FileInfo { name: info(path, &about).name, ..real })
    });
    match found {
        Ok(file) => Ok(Reply::File { file: Some(file) }),
        Err(why) if failed(&why).0 == Error::NotFound => Ok(Reply::File { file: None }),
        Err(why) => Err(why),
    }
}

pub fn list(path: &Path) -> io::Result<Reply> {
    let mut files = Vec::new();
    let folder = simple(&path.canonicalize()?);
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let mut path = folder.join(entry.file_name());
        if entry.file_type()?.is_symlink() {
            path = path.canonicalize().map_or(path, |real| simple(&real));
        }
        // One that has gone meanwhile, or a link to nothing.
        let Ok(about) = std::fs::metadata(&path) else { continue };
        if files.len() == ENTRIES {
            return Err(io::Error::other("the folder has too many files"));
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        files.push(FileInfo { name, ..info(&path, &about) });
    }
    Ok(Reply::Files { files })
}

/// Windows writes a path that it has looked up as `\\?\C:\…`, which no program shows a person.
fn simple(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(plain) if cfg!(windows) && !plain.starts_with("UNC") => PathBuf::from(plain),
        _ => path.to_owned(),
    }
}

/// Two instances of a plugin can write at the same time.
static WRITES: Mutex<()> = Mutex::new(());
/// The start of a name of a file that isn't whole yet. The number of our process follows.
const NEW: &str = ".new-";
/// One that is older was left behind by a crash.
const LEFT: Duration = Duration::from_secs(600);

/// Writes a file of the plugin's own, whole or not at all.
pub fn write(own: &Path, name: &str, bytes: &[u8]) -> Result<(), Failed> {
    if !is_file_name(name) {
        return Err((Error::NotAllowed, format!("{name} can't be the name of a file")));
    }
    let _turn = WRITES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let (mut others, mut size) = (0, bytes.len() as u64);
    for entry in std::fs::read_dir(own).into_iter().flatten().flatten() {
        let Ok(about) = entry.metadata() else { continue };
        let old = || about.modified().is_ok_and(|at| at.elapsed().is_ok_and(|age| age > LEFT));
        if entry.file_name().to_string_lossy().starts_with(NEW) && old() {
            let _ = std::fs::remove_file(entry.path());
        } else if entry.file_name() != OsStr::new(name) {
            others += 1;
            size += about.len();
        }
    }
    if others >= OWN_FILES || size > OWN_BYTES as u64 {
        return Err((Error::TooLarge, "its folder is full".into()));
    }
    let new = own.join(format!("{NEW}{}", std::process::id()));
    let whole = || -> io::Result<()> {
        private(own)?;
        let mut file = File::create(&new)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&new, own.join(name))
    };
    whole().map_err(|why| {
        let _ = std::fs::remove_file(&new);
        failed(&why)
    })
}

/// Takes one away. None there is as good.
pub fn remove(own: &Path, name: &str) -> Result<(), Failed> {
    if !is_file_name(name) {
        return Err((Error::NotAllowed, format!("{name} can't be the name of a file")));
    }
    match std::fs::remove_file(own.join(name)) {
        Err(why) if why.kind() != io::ErrorKind::NotFound => Err(failed(&why)),
        _ => Ok(()),
    }
}

/// Makes a folder that only this person can read.
fn private(folder: &Path) -> io::Result<()> {
    let mut make = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut make, 0o700);
    make.recursive(true).create(folder)
}
