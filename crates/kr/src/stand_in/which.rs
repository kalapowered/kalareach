// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The program that one of our shims stands in front of.

use crate::plugins::apps::usual_folders;
use std::path::{Path, PathBuf};

/// The first `name` that isn't ours, on `PATH` or else where installers put programs.
pub fn real_program(name: &str) -> Option<PathBuf> {
    let shims = crate::paths::root().join("shims");
    let shims = shims.canonicalize().unwrap_or(shims);
    let us = std::env::current_exe().and_then(|exe| exe.canonicalize()).ok();
    let ends: &[&str] = if cfg!(windows) { &[".exe", ".cmd", ".bat"] } else { &[""] };
    let path = std::env::var_os("PATH").unwrap_or_default();
    let plugin = crate::plugins::for_command(name);
    let own = plugin.iter().flat_map(|plugin| &plugin.program.folders);
    std::env::split_paths(&path)
        // An empty entry means this folder, and a bare name would be looked for on PATH again. On
        // Windows a PATH that ends in a semicolon is common and says nothing of the kind.
        .filter_map(|folder| match folder.as_os_str().is_empty() {
            false => Some(folder),
            true => (!cfg!(windows)).then(|| PathBuf::from(".")),
        })
        .chain(usual_folders(own))
        .filter(|folder| folder.canonicalize().map_or(true, |folder| folder != shims))
        .flat_map(|folder| ends.iter().map(move |end| folder.join(format!("{name}{end}"))))
        .find(|path| runs(path) && !ours(path, us.as_deref()))
}

/// This program, or the `kr` of another installation: its shim would hand the call straight back.
fn ours(path: &Path, us: Option<&Path>) -> bool {
    // On Windows a shim is a second name of `kr.exe`, so no name gives another installation's away.
    // Where it lies does: beside the key of that installation, wherever its program is.
    let key = crate::paths::machine_key();
    let shim = cfg!(windows)
        && path.parent().zip(key.file_name()).is_some_and(|(shims, key)| {
            shims.ends_with("shims") && shims.with_file_name(key).is_file()
        });
    shim || path.canonicalize().is_ok_and(|real| {
        us == Some(real.as_path()) || real.file_stem().is_some_and(|name| name == "kr")
    })
}

#[cfg(unix)]
fn runs(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata().is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0)
}

#[cfg(windows)]
fn runs(path: &Path) -> bool {
    path.is_file()
}
