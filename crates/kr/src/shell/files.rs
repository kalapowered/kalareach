// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The files that the lines in the start files load, and the links that put `kr` in front of
//! `claude` and `codex` inside a session. All of it lives in `kr`'s own folder.

use crate::paths;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, symlink};
use std::path::Path;

const SCRIPTS: [(&str, &str); 10] = [
    ("start.zsh", include_str!("scripts/start.zsh")),
    ("join.zsh", include_str!("scripts/join.zsh")),
    ("marks.zsh", include_str!("scripts/marks.zsh")),
    ("start.bash", include_str!("scripts/start.bash")),
    ("join.bash", include_str!("scripts/join.bash")),
    ("marks.bash", include_str!("scripts/marks.bash")),
    ("start.fish", include_str!("scripts/start.fish")),
    ("join.fish", include_str!("scripts/join.fish")),
    ("marks.fish", include_str!("scripts/marks.fish")),
    ("start.sh", include_str!("scripts/start.sh")),
];

/// The programs that `kr` stands in front of, to connect them. A name goes in here only together
/// with `kr` acting as that program when it is run by it, or the program stops working.
const SHIMS: &[&str] = &["claude", "codex", "opencode"];

/// Writes the files as this version of `kr` has them. A shell may be reading one right now, so
/// each is replaced whole.
pub fn write_files() -> io::Result<()> {
    let root = paths::root();
    let folder = root.join("shell");
    let shims = root.join("shims");
    for folder in [&folder, &shims] {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(folder)?;
    }
    for (name, script) in SCRIPTS {
        let quoted = quoted(&root, name.ends_with(".fish"));
        let text: Vec<u8> =
            script.split("@ROOT@").map(str::as_bytes).collect::<Vec<_>>().join(&*quoted);
        let file = folder.join(name);
        if fs::read(&file).is_ok_and(|old| old == text) {
            continue;
        }
        let new = folder.join(format!(".{name}.{}", std::process::id()));
        fs::write(&new, &text)?;
        fs::rename(&new, &file)?;
    }
    for name in SHIMS {
        match symlink("../bin/kr", shims.join(name)) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

/// The path as one word of a shell script.
pub fn quoted(path: &Path, fish: bool) -> Vec<u8> {
    let mut word = vec![b'\''];
    for &byte in path.as_os_str().as_bytes() {
        match byte {
            b'\'' if fish => word.extend(b"\\'"),
            b'\\' if fish => word.extend(b"\\\\"),
            b'\'' => word.extend(b"'\\''"),
            byte => word.push(byte),
        }
    }
    word.push(b'\'');
    word
}
