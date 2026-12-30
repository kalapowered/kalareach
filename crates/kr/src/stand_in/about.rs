// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a plugin is told when it stands in for its program.

use super::{Place, sys};
use kr_plugin_api::stand_in::StandIn;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The name of a folder or a file as a program would show it, with its links followed. On Windows
/// that name starts with "\\?\", which a program would keep and show, so it is only made whole.
fn real(path: &Path) -> Option<PathBuf> {
    if cfg!(windows) { std::path::absolute(path).ok() } else { path.canonicalize().ok() }
}

fn text(path: &Path) -> Option<String> {
    path.to_str().map(str::to_owned)
}

impl Place {
    /// None if one of the words or folders isn't text: then the program has to run plainly.
    /// `folder`: where the person is. `env`: the variables that the plugin wants to know.
    pub fn about(&self, args: &[OsString], folder: &Path, env: &[String]) -> Option<StandIn> {
        let args: Vec<String> =
            args.iter().map(|arg| arg.to_str().map(str::to_owned)).collect::<Option<_>>()?;
        let named = |arg: &String| {
            let path = folder.join(arg);
            let is_one = !arg.is_empty() && !arg.starts_with('-') && path.is_dir();
            is_one.then(|| real(&path)).flatten().and_then(|path| Some((arg.clone(), text(&path)?)))
        };
        Some(StandIn {
            folders: args.iter().filter_map(named).collect(),
            args,
            folder: text(&real(folder)?)?,
            session: std::env::var("KR_SESSION").ok(),
            terminal: sys::on_a_terminal(),
            env: env
                .iter()
                .filter_map(|name| Some((name.clone(), std::env::var(name).ok()?)))
                .collect(),
            program: text(&self.program)?,
            real: text(&real(&self.program)?)?,
            screen: text(&self.beside)?,
            proxy: None,
            group: sys::group(),
        })
    }
}
