// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Starting sessions: with a window that runs `kr`, or without one, and again after a reboot.

use super::attach::{self, Pending};
use super::{Hub, list};
use crate::agents::{apps, no};
use crate::hold;
use crate::{paths, system};
use kr_wire::{Got, TermSize, Why};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::timeout;

/// How long a terminal app has to show its window before the session starts without one.
const WINDOW: Duration = Duration::from_secs(10);

pub async fn start(
    hub: &Arc<Hub>,
    app: Option<String>,
    folder: Option<String>,
    window: bool,
    key: Option<&str>,
) -> Got {
    let id = key.map_or_else(hold::new_id, from_key);
    // A request that is sent again is answered the same way, also when its session has ended since.
    if hub.has_ended(&id) || attach::attach(hub, &id).await {
        return Got::Started { session: id };
    }
    let folder = match folder.as_deref().filter(|folder| !folder.is_empty()) {
        Some(folder) => expand(folder),
        None => paths::home(),
    };
    if !folder.is_dir() {
        return no(Why::Gone, "That folder isn't there.");
    }
    let startup = match app.as_deref() {
        None | Some("shell") => None,
        Some(app) => match apps::KNOWN.iter().find(|known| known.id == app) {
            Some(known) => known.commands.first().map(|command| (*command).to_owned()),
            None => return no(Why::Unsupported, "This computer can't start that."),
        },
    };
    hub.pending(&id, Pending { startup, ..Pending::default() });
    if window && system::can_open_windows() {
        match system::open_window(&id, &folder) {
            Ok(()) if appears(hub, &id).await => return Got::Started { session: id },
            Ok(()) => {
                system::forget_window(&id);
                tracing::warn!("no window came up, so the session starts without one");
            }
            Err(error) => tracing::warn!("couldn't open a window: {error:#}"),
        }
    }
    match headless(hub, &id, &folder).await {
        Ok(()) => Got::Started { session: id },
        Err(error) => {
            tracing::warn!("couldn't start a session: {error:#}");
            hub.take_pending(&id);
            no(Why::Other, "The session didn't start.")
        }
    }
}

/// The window that was just opened makes the session, and it is taken in.
async fn appears(hub: &Arc<Hub>, id: &str) -> bool {
    let there = async {
        // The window says when its holder is up. This also finds it when that word gets lost.
        while !attach::attach(hub, id).await {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    timeout(WINDOW, there).await.is_ok()
}

/// A session that no window shows: the person's login shell, as a new terminal would start it.
async fn headless(hub: &Arc<Hub>, id: &str, folder: &Path) -> anyhow::Result<()> {
    let mut start = hold::Start::new(
        id,
        paths::session_socket(id),
        system::login_shell(),
        folder.to_path_buf(),
        environment(),
    );
    start.size = TermSize { cols: 100, rows: 32 };
    tokio::task::spawn_blocking(move || hold::start(&start)).await??;
    anyhow::ensure!(attach::attach(hub, id).await, "the new session doesn't answer");
    Ok(())
}

/// What a terminal window would give its shell. The main process has what the service manager
/// gives it, and a login shell adds the rest.
fn environment() -> Vec<(OsString, OsString)> {
    const OURS: [&str; 8] = ["TERM", "SHLVL", "PWD", "OLDPWD", "_", "XPC_", "KR_", "NOTIFY_SOCKET"];
    const SERVICE: [&str; 5] =
        ["INVOCATION_ID", "JOURNAL_STREAM", "SYSTEMD_EXEC_PID", "MANAGERPID", "MEMORY_PRESSURE_"];
    let mut environment: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(name, _)| {
            let name = name.to_string_lossy();
            !OURS.iter().chain(&SERVICE).any(|ours| {
                if ours.ends_with('_') && ours.len() > 1 {
                    name.starts_with(ours)
                } else {
                    name == *ours
                }
            })
        })
        .collect();
    let mut set = |name: &str, value: OsString| {
        environment.retain(|(old, _)| old != name);
        environment.push((name.into(), value));
    };
    set("TERM", "xterm-256color".into());
    set("COLORTERM", "truecolor".into());
    set("HOME", paths::home().into());
    set("SHELL", system::login_shell().into());
    if ["LANG", "LC_ALL", "LC_CTYPE"].iter().all(|name| std::env::var_os(name).is_none()) {
        set("LANG", if cfg!(target_os = "macos") { "en_US.UTF-8" } else { "C.UTF-8" }.into());
    }
    environment
}

/// The same id for the same request, also from a main process of another version.
fn from_key(key: &str) -> String {
    // FNV-1a, because the standard library's hasher may change between versions.
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
    });
    format!("{hash:016x}")
}

pub fn expand(folder: &str) -> PathBuf {
    match folder.strip_prefix('~') {
        Some("") => paths::home(),
        Some(rest) if rest.starts_with('/') => paths::home().join(&rest[1..]),
        _ => PathBuf::from(folder),
    }
}

/// After a new start of the computer: the sessions that were open start again in their folders.
///
/// The list with their new ids is written before the first one starts, so that a main process that
/// ends half way goes on with the rest, and none is started twice.
pub async fn restore(hub: &Arc<Hub>, mut saved: list::Saved) {
    if saved.boot != system::boot_id() {
        saved.boot = system::boot_id();
        for entry in &mut saved.sessions {
            entry.id = hold::new_id();
            entry.restored = true;
            entry.start = true;
        }
        if let Err(error) = list::write(&saved) {
            tracing::warn!("couldn't write the list of sessions: {error}");
        }
    }
    let name = hub.machine().name;
    for entry in saved.sessions.into_iter().filter(|entry| entry.start) {
        // A window that the system opened again after the restart is there already.
        if hub.session(&entry.id).is_some() || hub.has_window_session_in(&entry.folder) {
            continue;
        }
        let note = format!("Started again after {name} restarted.");
        let pending =
            Pending { startup: None, note: Some(note), restored: true, number: entry.number };
        hub.pending(&entry.id, pending);
        let folder = Some(PathBuf::from(&entry.folder))
            .filter(|folder| folder.is_dir())
            .unwrap_or_else(paths::home);
        if let Err(error) = headless(hub, &entry.id, &folder).await {
            tracing::warn!("couldn't start a session in {} again: {error:#}", entry.folder);
        }
    }
}
