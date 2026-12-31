// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Files that a program points at or prints: a picture in the terminal, a link to a document.

use crate::hub::Cx;
use crate::really::away;
use crate::term::Gift;
use crate::{link, system};
use kr_wire::What;
use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

/// The files that a session remembers, and the room for those that came in the output itself.
const MOST: usize = 100;
const ROOM: u64 = 100 << 20;

#[derive(Default)]
pub struct Files {
    /// Those in the conversation already, so that each is there once.
    shown: Arc<Mutex<VecDeque<PathBuf>>>,
    /// Those written here, with their size.
    saved: VecDeque<(PathBuf, u64)>,
}

impl Files {
    pub fn give(&mut self, cx: &Cx, at: u64, gift: &Gift) {
        let name = match gift {
            Gift::Path(path) => path,
            Gift::Data { name, .. } => name,
        };
        // `ls` links every file it lists. Only what a person opens to look at counts.
        let wanted = ["image/", "video/", "application/pdf", "application/zip"];
        // By the name alone: a look at the file may hang, which this task must not.
        let mime = link::mime(name);
        if !wanted.iter().any(|kind| mime.starts_with(kind)) {
            return;
        }
        let path = match gift {
            Gift::Path(path) => {
                let path = PathBuf::from(path);
                Some(path).filter(|path| path.is_absolute() && !system::elsewhere(path))
            }
            Gift::Data { name, bytes } => self.save(cx.session(), at, name, bytes),
        };
        let Some(path) = path else { return };
        let (cx, shown) = (cx.clone(), self.shown.clone());
        tokio::spawn(async move {
            // A disk on a server may not answer, and macOS may ask the person first.
            let look = move || {
                (!away(&path) && path.is_file())
                    .then(|| (link::file_ref(&path.to_string_lossy()), path))
            };
            let Some(Some((file, path))) = system::aside(look).await else { return };
            {
                let mut shown = shown.lock().unwrap_or_else(PoisonError::into_inner);
                if shown.contains(&path) {
                    return;
                }
                shown.push_back(path);
                if shown.len() > MOST {
                    shown.pop_front();
                }
            }
            cx.put(format!("file-{at}"), What::File { file });
        });
    }

    /// Keeps a file that came in the output itself, beside what phones send to the session.
    fn save(&mut self, session: &str, at: u64, name: &str, bytes: &[u8]) -> Option<PathBuf> {
        let size = bytes.len() as u64;
        if size > ROOM {
            return None;
        }
        let name =
            Path::new(name).file_name()?.to_string_lossy().trim_start_matches('.').to_owned();
        let path = link::session_folder(session).ok()?.join(format!("{at}-{name}"));
        let mut file = std::fs::File::create_new(&path).ok()?;
        system::make_private(&path).ok()?;
        file.write_all(bytes).ok()?;
        self.saved.push_back((path.clone(), size));
        while self.saved.len() > MOST || self.saved.iter().map(|(_, size)| size).sum::<u64>() > ROOM
        {
            if let Some((oldest, _)) = self.saved.pop_front() {
                let _ = std::fs::remove_file(oldest);
            }
        }
        Some(path)
    }
}
