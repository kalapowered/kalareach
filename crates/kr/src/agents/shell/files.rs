// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Files that a program points at or prints: a picture in the terminal, a link to a document.

use crate::hub::Cx;
use crate::term::Gift;
use crate::{link, paths, system};
use kr_wire::What;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The files that are in the conversation already, so that each is there once.
#[derive(Default)]
pub struct Files {
    shown: BTreeSet<PathBuf>,
}

impl Files {
    pub fn give(&mut self, cx: &Cx, at: u64, gift: &Gift) {
        let path = match gift {
            Gift::Path(path) => PathBuf::from(path),
            Gift::Data { name, bytes } => {
                let Some(path) = save(cx.session(), at, name, bytes) else { return };
                path
            }
        };
        let file = link::file_ref(&path.to_string_lossy());
        // `ls` links every file it lists. Only what a person opens to look at counts.
        let wanted = ["image/", "video/", "application/pdf", "application/zip"]
            .iter()
            .any(|kind| file.mime.starts_with(kind));
        if !wanted || !path.is_absolute() || system::elsewhere(&path) {
            return;
        }
        if !path.is_file() || !self.shown.insert(path) {
            return;
        }
        cx.put(format!("file-{at}"), What::File { file });
    }
}

/// Keeps a file that came in the output itself.
fn save(session: &str, at: u64, name: &str, bytes: &[u8]) -> Option<PathBuf> {
    let name = Path::new(name).file_name()?.to_string_lossy().trim_start_matches('.').to_owned();
    let dir = paths::root().join("files").join(session);
    std::fs::create_dir_all(&dir).ok()?;
    system::make_private(&dir).ok()?;
    let path = dir.join(format!("{at}-{name}"));
    std::fs::write(&path, bytes).ok()?;
    system::make_private(&path).ok()?;
    Some(path)
}
