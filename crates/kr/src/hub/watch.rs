// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr main --watch`: what Windows runs at logon, and what `kr` starts where there is no launchd
//! or systemd. It does for the main process what those do: starts it again when it dies, so that a
//! new version that can't stay up gives way without anybody typing `kr`.

use crate::{paths, update};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

/// Not more often than this, so that one that can't start doesn't keep the computer busy.
const APART: Duration = Duration::from_secs(5);

/// This process stays as it was started, over every update, so it does as little as it can. With
/// `replace` its first main process takes over from one that may hold the lock for a moment more.
pub fn watch(replace: bool) -> ExitCode {
    let mut takes_over = replace.then_some("--replace");
    loop {
        let started = Instant::now();
        // The installed version each time, which may be another than this one by now.
        let mut main = Command::new(paths::this_kr());
        main.args(["main", "--watched"]).args(takes_over.take());
        match main.status().ok().and_then(|status| status.code()) {
            // It was asked to end, or one is running already.
            Some(0) => return ExitCode::SUCCESS,
            Some(update::RESTART) => {}
            _ => std::thread::sleep(APART.saturating_sub(started.elapsed())),
        }
        // Uninstalled, or the folder is gone otherwise: there is nothing left to look after.
        if !paths::run().exists() {
            return ExitCode::SUCCESS;
        }
    }
}
