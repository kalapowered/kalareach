// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Starting sessions: with a window that runs `kr`, or without one, and again after a reboot.

use super::attach::{self, Pending, Window};
use super::{Hub, list, session};
use crate::hold;
use crate::hub::call::no;
use crate::plugins::apps;
use crate::shells::Shell;
use crate::{paths, system};
use kr_wire::{Got, TermSize, Why};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::{Instant, sleep_until, timeout};

/// How long a window that a phone asked for may take before the session starts without it. A window
/// that comes later shows the session. On a Mac the phone, which may wait only five seconds, has
/// its answer within four. Elsewhere a terminal app that starts from cold takes longer, and what
/// its window says about itself is worth the wait.
const WINDOW: Duration = Duration::from_secs(if cfg!(target_os = "macos") { 3 } else { 10 });

/// How long a session that is starting may take to be taken in, for a window that asks for it.
const TAKEN_IN: Duration = Duration::from_secs(10);

pub async fn start(
    hub: &Arc<Hub>,
    app: Option<String>,
    folder: Option<String>,
    window: bool,
    key: Option<&str>,
) -> Got {
    // The phone counts from the moment it asks, so all that follows is inside this time.
    let by = Instant::now() + WINDOW;
    let id = key.map_or_else(hold::new_id, from_key);
    // A request that is sent again is answered the same way, also when its session has ended since.
    if hub.has_ended(&id) || attach::attach(hub, &id).await {
        return Got::Started { session: id };
    }
    let folder = match folder.as_deref().filter(|folder| !folder.is_empty()) {
        Some(folder) => expand(folder),
        None => paths::home(),
    };
    let there = folder.clone();
    match system::aside(move || there.is_dir()).await {
        Some(true) => {}
        Some(false) => return no(Why::Gone, "That folder isn't there."),
        None => return no(Why::Other, "This computer didn't let KalaReach look at that folder."),
    }
    let startup = match app.as_deref() {
        None | Some("shell") => None,
        Some(app) => match apps::start_line(app, "", &Shell::login()) {
            Some(line) => Some(line),
            // The shell knows its alias once it asks for the first line.
            None => match app.strip_prefix("alias/").filter(|name| hub.has_alias(name)) {
                Some(name) => Some(name.to_owned()),
                None => return no(Why::Unsupported, "This computer can't start that."),
            },
        },
    };
    let (wants, asked) = oneshot::channel();
    let wants = window.then_some(wants);
    hub.pending(&id, Pending { startup: startup.clone(), window: wants, ..Pending::default() });
    let mut there = None;
    if window {
        // Whether a window may still come, and what the phone is told where none can.
        let (mut coming, mut note) = (true, None);
        let (opening, mut asked, mut opened) = (open_window(&id), asked, false);
        tokio::pin!(opening);
        // The window may ask before the call that opened it has returned.
        loop {
            tokio::select! {
                window = &mut asked => {
                    there = window.ok();
                    break;
                }
                result = &mut opening, if !opened => {
                    opened = true;
                    match result {
                        Ok(Some(true)) => continue,
                        Ok(None) => coming = false,
                        Ok(Some(false)) => {
                            coming = false;
                            note = Some("No terminal app was found, so it runs without a window.");
                        }
                        Err(error) => {
                            tracing::warn!("couldn't open a window: {error:#}");
                            coming = false;
                            note = Some("No window opened, so it runs without one.");
                        }
                    }
                    break;
                }
                () = sleep_until(by) => break,
            }
        }
        if there.is_none() {
            // A window that asks from now on is shown the session that starts without it.
            hub.take_window(&id);
            let note = note.map(Into::into);
            let startup = startup.clone();
            let pending = Pending { startup, note, window_late: coming, ..Pending::default() };
            hub.pending(&id, pending);
        }
    }
    let (record, answer) = there.map(|window: Window| (window.start, window.started)).unzip();
    let in_window = record.is_some();
    let mut began = begin(hub, &id, &folder, record).await;
    let shown = in_window && began.is_ok();
    // A window's own shell that can't be run doesn't take the session with it.
    if let Err(error) = &began
        && in_window
    {
        tracing::warn!("couldn't start a session as the window would: {error:#}");
        // The window is there and shows the session all the same.
        let pending = Pending { startup, window_late: true, ..Pending::default() };
        hub.pending(&id, pending);
        began = begin(hub, &id, &folder, None).await;
    }
    if let Some(answer) = answer {
        let _ = answer.send(shown);
    }
    match began {
        Ok(()) => Got::Started { session: id },
        Err(error) => {
            tracing::warn!("couldn't start a session: {error:#}");
            hub.take_pending(&id);
            no(Why::Other, "The session didn't start.")
        }
    }
}

/// Asks the system for a window that shows the session. `None` where there is no screen, and
/// `Some(false)` where no terminal app was found.
async fn open_window(id: &str) -> anyhow::Result<Option<bool>> {
    let id = id.to_owned();
    tokio::task::spawn_blocking(move || {
        if !system::can_open_windows() {
            return Ok(None);
        }
        system::open_window(&id).map(Some)
    })
    .await?
}

/// The window that was opened for a phone asks for its session with the start record that it
/// made. True if the session started in it. Otherwise it starts, or has started, without the
/// window, which only shows it.
pub async fn for_window(hub: &Arc<Hub>, start: hold::Start) -> bool {
    let id = start.session.clone();
    let (started, answer) = oneshot::channel();
    let wants = hub.take_window(&id);
    if wants.is_some_and(|wants| wants.send(Window { start, started }).is_ok())
        && let Ok(started) = answer.await
    {
        return started;
    }
    if hub.is_pending(&id) {
        appears(hub, &id).await;
    }
    false
}

/// The session that is starting is taken in.
async fn appears(hub: &Arc<Hub>, id: &str) {
    let there = async {
        while !attach::attach(hub, id).await {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let _ = timeout(TAKEN_IN, there).await;
}

/// A session that this process starts, in a window that asked for it or in none: the person's
/// login shell, as a new terminal would start it. Whoever starts a session decides whose
/// permissions macOS takes it to have, so it is `kr`'s for every session that a phone asked for.
/// In a window it is what that window would have started: its shell, its environment, its terminal
/// and its size.
async fn begin(
    hub: &Arc<Hub>,
    id: &str,
    folder: &Path,
    window: Option<hold::Start>,
) -> anyhow::Result<()> {
    hub.made_here(id);
    let (name, folder) = (id.to_owned(), folder.to_path_buf());
    tokio::task::spawn_blocking(move || {
        let (session, socket) = (name.clone(), paths::session_socket(&name));
        let start = match window {
            Some(window) => hold::Start {
                session,
                socket,
                folder,
                own_window: true,
                from_window: false,
                ..window
            },
            None => {
                // Asking for the environment runs a program, which is nothing for the shared
                // threads.
                let (shell, env) = (system::login_shell(), system::environment());
                let mut start = hold::Start::new(&session, socket, shell, folder, env);
                start.size = TermSize { cols: 100, rows: 32 };
                start
            }
        };
        hold::start(&start)
    })
    .await??;
    anyhow::ensure!(attach::attach(hub, id).await, "the new session doesn't answer");
    Ok(())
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
        Some(rest) if rest.starts_with(std::path::is_separator) => paths::home().join(&rest[1..]),
        _ => PathBuf::from(folder),
    }
}

/// How many restarts a session comes back through while nobody looks at it.
const CHANCES: u32 = 3;

/// After a new start of the computer, or a new sign-in where the sessions end with that: those that
/// were open get new ids and wait in the list until `restore` starts them.
///
/// The list with their new ids is written before the first one starts, so that a main process that
/// ends half way goes on with the rest, and none is started twice.
pub fn due(hub: &Hub, mut saved: list::Saved) -> Vec<list::Entry> {
    let restarted = saved.boot != system::boot_id();
    if restarted || saved.signed_out() {
        // From another sign-in, such as one over SSH. It goes on as it is.
        let goes_on = |entry: &mut list::Entry| !restarted && attach::holder_runs(&entry.id);
        let running: Vec<_> = saved.sessions.extract_if(.., goes_on).collect();
        saved.boot = system::boot_id();
        saved.sign_in = system::sign_in();
        saved.told = false;
        // What nobody has looked at since it came back gets two more chances: updates that
        // restart the computer come in rounds. What nobody ever typed into is just gone.
        saved.sessions.retain_mut(|entry| {
            entry.unused = match (entry.restored, entry.start) {
                (false, _) => 0,
                // Not started before the computer went down again, so nobody could look.
                (true, true) => entry.unused,
                (true, false) => entry.unused + 1,
            };
            !entry.untouched && entry.unused < CHANCES
        });
        for entry in &mut saved.sessions {
            // Made from the old one, so that a main process that couldn't write it down arrives at
            // the same and starts nothing twice.
            entry.id = from_key(&format!("{} {}", entry.id, saved.boot));
            entry.restored = true;
            entry.start = true;
            // Not one from before the last restart that the person has left behind.
            entry.agent.take_if(|agent| agent.passed);
            if let Some(agent) = &mut entry.agent {
                agent.stopped = true;
            }
        }
        // Nor does it take the place of one that comes back, as a window does that opens now.
        saved.stood_for.extend(running.iter().map(|entry| entry.id.clone()));
        hub.state().stood_for.extend(running.iter().map(|entry| entry.id.clone()));
        saved.sessions.extend(running);
        if let Err(error) = list::write(&saved) {
            tracing::warn!("couldn't write the list of sessions: {error}");
        }
    }
    let mut due = saved.sessions;
    due.retain(|entry| entry.start && hub.session(&entry.id).is_none());
    due.iter().cloned().for_each(|entry| hub.keep_for_later(entry));
    due
}

/// A desktop's sessions start when the person has logged in, so that they can open things on the
/// screen. Somebody who opens a session from elsewhere first is there too, and gets them without
/// one. A computer without a login screen starts them at once.
async fn somebody_there(hub: &Hub) {
    while system::expects_screen() && !hub.has_session() && !hub.machine().can_show_windows {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

pub(super) fn agent_note(agent: &list::Agent) -> String {
    format!("The computer restarted or you signed out while {} was running here.", agent.name)
}

/// The sessions that were open start again in their folders.
pub async fn restore(hub: Arc<Hub>, due: Vec<list::Entry>) {
    if due.is_empty() {
        return;
    }
    somebody_there(&hub).await;
    let name = hub.machine().name;
    for entry in due {
        // It may have been found running, and may even have ended since.
        if hub.session(&entry.id).is_some() || hub.has_ended(&entry.id) {
            hub.forget_later(&entry.id);
            continue;
        }
        // A window that the system opened again after the restart stands for one that had one.
        if entry.had_window
            && let Some(window) = hub.window_session_in(&entry.folder).await
            && hub.stand_for(&window, entry.number, entry.agent.clone())
        {
            hub.forget_later(&entry.id);
            continue;
        }
        let note = match &entry.agent {
            Some(agent) => agent_note(agent),
            None => format!("Started again after {name} restarted or you signed out."),
        };
        let note = Some(note);
        let pending = Pending {
            note,
            restored: true,
            unused: entry.unused,
            number: entry.number,
            had_window: entry.had_window,
            agent: entry.agent.clone(),
            ..Pending::default()
        };
        hub.pending(&entry.id, pending);
        let there = PathBuf::from(&entry.folder);
        let folder = system::aside(move || there.is_dir().then_some(there)).await.flatten();
        let folder = folder.unwrap_or_else(paths::home);
        // Its new id can be worked out, so somebody else on this computer could hold the pipe of
        // that name. With a number that nobody knows, nobody does. A holder of ours that listens
        // already, started by a main process that ended just then, keeps its own.
        #[cfg(windows)]
        {
            let socket = paths::session_socket(&entry.id);
            if kr_hold::windows::pipe::Stream::connect(&socket).is_err()
                && let Err(error) = super::run::renumber(&socket)
            {
                tracing::warn!("couldn't name a session's pipe: {error}");
            }
        }
        if let Err(error) = begin(&hub, &entry.id, &folder, None).await {
            // It stays in the list, for the next restart of the computer.
            tracing::warn!("couldn't start a session in {} again: {error:#}", entry.folder);
            continue;
        }
        // Or one opened while this one started.
        if entry.had_window
            && let Some(window) = hub.window_session_in(&entry.folder).await
            && let Some(mail) = hub.stand_in(&window, &entry.id)
        {
            let (done, _) = oneshot::channel();
            let _ = mail.try_send(session::Mail::Close { done });
        }
    }
}
