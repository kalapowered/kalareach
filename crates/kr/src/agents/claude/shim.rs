// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `claude` in a session, which is `kr` under that name. It runs Claude Code without the hooks of
//! Pushary, which would ask on the phone what KalaReach asks already. Only this Claude Code is
//! without its key: the person's settings and every other program are as before.

use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;

/// The words for Claude Code, if we were started as `claude`.
pub fn asked() -> Option<Vec<OsString>> {
    let mut args = std::env::args_os();
    let first = args.next()?;
    let claude = Path::new(&first).file_stem().is_some_and(|name| name == "claude");
    claude.then(|| args.collect())
}

#[cfg(unix)]
pub fn launch(args: Vec<OsString>) -> ExitCode {
    use std::os::unix::process::CommandExt;
    let Some(claude) = crate::agents::which::real_program("claude") else {
        eprintln!("claude: command not found");
        return ExitCode::from(127);
    };
    // Its hooks find no key and no file with one, so they do nothing and it asks as it always did.
    let why = std::process::Command::new(claude)
        .args(args)
        .env_remove("PUSHARY_API_KEY")
        .env("PUSHARY_CONFIG_FILE", crate::paths::root().join("no-pushary"))
        .exec();
    eprintln!("claude: {why}");
    ExitCode::from(126)
}

/// Windows has no shims yet.
#[cfg(windows)]
pub fn launch(_args: Vec<OsString>) -> ExitCode {
    eprintln!("claude: command not found");
    ExitCode::from(127)
}
