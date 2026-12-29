// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Starting a holder, the same from a window and from the main process.

use crate::{Start, Started};
use std::io::{self, BufRead, BufReader, Write};
#[cfg(target_os = "linux")]
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// Starts a holder for this record and returns once it listens. It blocks, so give it a thread.
pub fn start(start: &Start) -> io::Result<Started> {
    let record = serde_json::to_vec(start).map_err(io::Error::other)?;
    let kr = std::env::current_exe()?;
    // A scope of its own keeps the session when the service or the login that started it ends.
    if let Some(mut scoped) = scope(&start.session) {
        scoped.arg(&kr).arg("hold");
        if let Ok(started) = launch(scoped, &record) {
            return Ok(started);
        }
    }
    let mut plain = Command::new(&kr);
    plain.arg("hold");
    launch(plain, &record)
}

fn launch(mut command: Command, record: &[u8]) -> io::Result<Started> {
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = command.spawn()?;
    // A holder that fails early closes the pipe. Its answer says why.
    if let Some(mut to) = child.stdin.take() {
        let _ = to.write_all(record);
    }
    let mut line = String::new();
    if let Some(from) = child.stdout.take() {
        BufReader::new(from).read_line(&mut line)?;
    }
    // The process that we started leaves as soon as the holder has let go of us.
    let _ = child.wait();
    match line.trim_end() {
        "ok" => Ok(Started::New),
        "there" => Ok(Started::There),
        other => {
            let why = other.strip_prefix("error: ").unwrap_or("the session didn't start");
            Err(io::Error::other(why.to_owned()))
        }
    }
}

/// `systemd-run` for a scope of the person's own manager, when there is one that stays after they
/// log out. Without lingering the scope would end with the login anyway.
#[cfg(target_os = "linux")]
fn scope(session: &str) -> Option<Command> {
    // SAFETY: takes no pointer.
    let uid = unsafe { libc::getuid() };
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let runtime = runtime.unwrap_or_else(|| format!("/run/user/{uid}").into());
    let lingering = PathBuf::from("/var/lib/systemd/linger").join(user_name()?).exists();
    if !lingering || !runtime.join("systemd/private").exists() {
        return None;
    }
    let mut command = Command::new("systemd-run");
    command
        .args(["--user", "--scope", "--collect", "--quiet"])
        .arg(format!("--description=KalaReach session {session}"))
        .arg("--")
        .env("XDG_RUNTIME_DIR", runtime);
    Some(command)
}

#[cfg(not(target_os = "linux"))]
fn scope(_session: &str) -> Option<Command> {
    None
}

#[cfg(target_os = "linux")]
fn user_name() -> Option<std::ffi::OsString> {
    let user = super::user()?;
    Some(user.name)
}
