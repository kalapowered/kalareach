// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A file that something else adds to. Another one can take its name at any time, and then that one
//! is read from its start.

use crate::files::open;
use crate::waiting::Waiting;
use std::fs::{File, Metadata};
use std::future::pending;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};
use tokio::time::sleep;

/// Nothing is looked at more often.
const OFTEN: Duration = Duration::from_millis(20);

pub struct Grows {
    path: PathBuf,
    pub from: u64,
    every: Duration,
    pub cut: Option<u32>,
    /// The one that was read last.
    which: Option<Which>,
}

/// One file, whatever its name. A number is given again on some systems once its file is gone, so
/// the time counts too, where the system knows when it was made.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Which {
    disk: u64,
    number: u64,
    made: Option<SystemTime>,
}

impl Grows {
    pub fn new(path: PathBuf, from: u64, every: u32, cut: Option<u32>) -> Grows {
        let every = Duration::from_millis(u64::from(every)).max(OFTEN);
        Grows { path, from, every, cut, which: None }
    }

    /// Waits until there is more and adds it. False: there is nothing new, and it wanted what is
    /// there `now`.
    pub async fn more(&mut self, to: &Mutex<Waiting>, most: usize, now: bool) -> bool {
        let lock = || to.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let place = lock().end_place();
            let (path, which) = (self.path.clone(), self.which);
            let looked = tokio::task::spawn_blocking(move || grown(&path, which, place, most));
            let grown = match looked.await {
                Ok(grown) => grown.unwrap_or_default(), // it isn't there yet
                // The runtime ends.
                Err(_) => return pending().await,
            };
            self.which = grown.which.or(self.which);
            match grown {
                Grown { anew: false, bytes, .. } if bytes.is_empty() => {
                    if now {
                        return false;
                    }
                    sleep(self.every).await;
                }
                grown => {
                    let mut waiting = lock();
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
    which: Option<Which>,
    anew: bool,
}

fn grown(path: &Path, last: Option<Which>, place: u64, most: usize) -> io::Result<Grown> {
    let anew = |now: Which, length: u64| length < place || last.is_some_and(|last| last != now);
    let (which, about) = look(path)?;
    if !about.is_file() || about.len() == place && !anew(which, about.len()) {
        return Ok(Grown { which: Some(which), ..Grown::default() });
    }
    let (mut file, about) = open(path)?;
    // Another one can have taken its name just now.
    let which = Which::of(&file, &about)?;
    let anew = anew(which, about.len());
    let from = if anew { 0 } else { place };
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::with_capacity(about.len().saturating_sub(from).min(most as u64) as usize);
    file.take(most as u64).read_to_end(&mut bytes)?;
    Ok(Grown { bytes, which: Some(which), anew })
}

/// Which file has this name now, without opening it to read.
#[cfg(unix)]
fn look(path: &Path) -> io::Result<(Which, Metadata)> {
    let about = std::fs::metadata(path)?;
    Ok((Which::about(&about), about))
}

#[cfg(windows)]
fn look(path: &Path) -> io::Result<(Which, Metadata)> {
    use std::os::windows::fs::OpenOptionsExt;
    let file = File::options().access_mode(0).open(path)?;
    let about = file.metadata()?;
    Ok((Which::of(&file, &about)?, about))
}

#[cfg(unix)]
impl Which {
    fn about(about: &Metadata) -> Which {
        use std::os::unix::fs::MetadataExt;
        Which { disk: about.dev(), number: about.ino(), made: about.created().ok() }
    }

    fn of(_: &File, about: &Metadata) -> io::Result<Which> {
        Ok(Which::about(about))
    }
}

#[cfg(windows)]
impl Which {
    /// A new file that takes the name of one within some seconds gets that one's time here, so its
    /// number says more.
    fn of(file: &File, about: &Metadata) -> io::Result<Which> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        // SAFETY: plain data, and all zeroes is its start.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the handle is open for as long as the call takes, and `info` is what it fills in.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let number = u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow);
        let disk = u64::from(info.dwVolumeSerialNumber);
        Ok(Which { disk, number, made: about.created().ok() })
    }
}
