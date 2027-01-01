// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Finding holders and giving each session its task, new ones and ones that ran before the main
//! process did.

use super::session::{Cx, Mail, Start, Task, now};
use super::{Hub, Live, Owner, stash, talk};
use crate::hold::{Client, From, Screen, greets};
use crate::shells::Shell;
use crate::term::View;
use crate::{paths, plugins, system};
use kr_wire::{Session, SessionKind, SessionState, What};
use std::collections::HashSet;
use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};

/// A holder that hasn't answered for this long hangs, unless the others are as slow.
const HANGS: Duration = Duration::from_secs(2);
/// One that can't be taken in is asked again less and less often, down to this.
const AGAIN: Duration = Duration::from_secs(60);

/// What is known about a session before its holder is there.
#[derive(Default)]
pub struct Pending {
    /// Typed at its first prompt.
    pub startup: Option<String>,
    /// Where a window that was opened for this session is heard, until it has asked.
    pub window: Option<oneshot::Sender<Window>>,
    /// A window was asked for, the session starts without it, and it may still come.
    pub window_late: bool,
    /// Said first in its conversation.
    pub note: Option<String>,
    pub restored: bool,
    /// The restored session had a window before the restart.
    pub had_window: bool,
    /// And how many restarts it has come back through without use.
    pub unused: u32,
    pub number: u32,
    pub agent: Option<super::list::Agent>,
    /// This main process makes the session itself, so no other one has answered its programs.
    pub made_here: bool,
}

/// What a window that was opened for a session asks for.
pub struct Window {
    /// The start record that it made, as it would have used it itself.
    pub start: crate::hold::Start,
    /// Told whether its session started.
    pub started: oneshot::Sender<bool>,
}

/// Every holder that has a socket, side by side. Gives back those that are there and couldn't be
/// taken in, or haven't answered yet while no other one did for a while: the phones wait for this.
pub async fn all(hub: &Arc<Hub>) -> Vec<String> {
    let Ok(sockets) = std::fs::read_dir(paths::sockets()) else { return Vec::new() };
    let (mut all, mut missing) = (JoinSet::new(), HashSet::new());
    for socket in sockets.flatten() {
        // Windows keeps the number of a pipe in a file of its own beside the socket's.
        if let Ok(id) = socket.file_name().into_string()
            && !id.contains('.')
        {
            missing.insert(id.clone());
            let hub = hub.clone();
            all.spawn(async move { (attach(&hub, &id).await, id) });
        }
    }
    while let Ok(Some(one)) = timeout(HANGS, all.join_next()).await {
        if let Ok((true, id)) = one {
            missing.remove(&id);
        }
    }
    // One that is only slow is still taken in.
    all.detach_all();
    missing.retain(|id| paths::session_socket(id).exists());
    missing.into_iter().collect()
}

/// Tries again to take in a holder that didn't answer, until it does or is gone.
pub async fn keep_trying(hub: Arc<Hub>, id: String) {
    let mut pause = HANGS;
    loop {
        greets(&id).await;
        if attach(&hub, &id).await {
            return;
        }
        if !paths::session_socket(&id).exists() {
            return hub.is_gone(&id);
        }
        sleep(pause).await;
        pause = (pause * 2).min(AGAIN);
    }
}

/// True if the session is there now.
pub async fn attach(hub: &Arc<Hub>, id: &str) -> bool {
    if hub.session(id).is_some() {
        return true;
    }
    // A name from outside is looked at before anything is kept about it.
    if id.is_empty() || id.contains(['/', '\\', '.']) || !paths::session_socket(id).exists() {
        return false;
    }
    // One at a time for each session, so that it is taken in once.
    let turn = hub.attaching(id);
    let _turn = turn.lock().await;
    hub.session(id).is_some() || take_in(hub, id).await
}

/// The process that a version from before plugins had in front. A module that had nothing to keep
/// left no name either, and then the process says which program it is.
fn was_in_front(left: &stash::Resumed) -> Option<Owner> {
    let running = system::process(left.program);
    let kept = left.over.as_ref().map(|(name, _)| name);
    let name = kept.or(running.as_ref().map(|program| &program.name))?;
    let plugin = plugins::for_command(name)?.id.clone();
    let still = running.as_ref().is_some_and(|program| program.name == *name);
    let started = kr_hold::started(left.program).filter(|_| still).unwrap_or_default();
    Some(Owner { plugin, pid: left.program, started })
}

async fn take_in(hub: &Arc<Hub>, id: &str) -> bool {
    if hub.has_ended(id) {
        return false;
    }
    let screen = || Screen { id: "main".to_owned(), size: None };
    // Once to ask where to go on, and then from there.
    let (info, left, sent) = {
        let (client, _) = match Client::attach(id, screen(), From::Now).await {
            Ok(attached) => attached,
            Err(error) => {
                let kind = error.downcast_ref::<Error>().map(Error::kind);
                // It connects again, which a holder that hangs may have no more room for, and waits
                // for locks, which on a network drive can take a while.
                if matches!(kind, Some(ErrorKind::ConnectionRefused | ErrorKind::NotFound)) {
                    let id = id.to_owned();
                    let _ = tokio::task::spawn_blocking(move || forget_dead(&id)).await;
                }
                return false;
            }
        };
        let Ok(info) = client.info().await else { return false };
        // No answer is not the same as nothing kept: what is kept is not to be written over.
        let Ok(left) = stash::kept(&client).await else { return false };
        let Ok(sent) = stash::sent(&client).await else { return false };
        (info, left, sent)
    };
    let from = left.as_ref().map_or(From::Start, |left| From::Offset(left.offset));
    let Ok((client, news)) = Client::attach(id, screen(), from).await else { return false };

    let pending = hub.take_pending(id);
    let entry = hub.entry(id);
    // Only a window that has just been opened takes the place of a restored session, not one that
    // was there before this main process.
    let newcomer = left.is_none() && entry.is_none();
    // What the phones saw last stands: a new main process changes nothing that a person sees. Where
    // the shell's process is may be somewhere else: not every shell moves its process.
    let shown = left.as_ref().map(|left| left.kept.folder.clone());
    // The list may be a moment older than this, when the person logged out right after a use.
    let used = left.as_ref().is_some_and(|left| left.kept.restored == Some(false));
    let phone_typed = left.as_ref().map_or(0, |left| left.kept.phone_typed);
    let hidden = left.as_ref().is_some_and(|left| left.kept.hidden);
    let asked = left.as_ref().map(|left| left.kept.asked.clone()).unwrap_or_default();
    let names = left.as_ref().map(|left| left.kept.names.clone()).unwrap_or_default();
    hub.state().asks.names.extend(names);
    let untouched = !pending.restored
        && pending.startup.is_none()
        && phone_typed == 0
        && entry.as_ref().map_or(newcomer, |entry| entry.untouched);
    let folder = shown
        .filter(|folder| !folder.is_empty())
        .or_else(|| entry.as_ref().map(|entry| entry.folder.clone()))
        .or_else(|| system::folder_of(info.shell).map(|at| at.to_string_lossy().into_owned()))
        .unwrap_or_else(|| paths::home().to_string_lossy().into_owned());
    let mut unlisted = false;
    let (view, mut conversation, kept, resumed, lost) = match left {
        Some(mut left) => {
            left.kept.talk.resume();
            let front = was_in_front(&left.resumed).unwrap_or_default();
            unlisted = left.kept.talk.taken_over(&sent, &front);
            hub.plugins.restore(id, &mut left.resumed);
            let lost = info.first > left.offset;
            let mut view = View::restore(left.size, left.offset, &left.snapshot, id);
            view.prompt_end = left.prompt_end;
            (
                view,
                left.kept.talk,
                Some((
                    left.kept.state,
                    left.kept.line,
                    left.kept.title,
                    left.kept.ran,
                    left.kept.active,
                    left.kept.number,
                )),
                Some(left.resumed),
                lost,
            )
        }
        None => {
            let view = View::new(info.size, info.first, id);
            (view, talk::Talk::new(epoch()), None, None, false)
        }
    };
    if lost {
        conversation = conversation.again(epoch());
    }
    let (state, line, title, ran, active, number) = kept.unwrap_or_else(|| {
        (SessionState::Idle, String::new(), String::new(), String::new(), now(), 0)
    });
    let number = [pending.number, entry.as_ref().map_or(0, |entry| entry.number), number]
        .into_iter()
        .find(|number| *number != 0)
        .unwrap_or(0);
    // One that a window shows now is in use, whatever was written down before.
    let restored = !info.desk.window
        && (pending.restored || !used && entry.as_ref().is_some_and(|entry| entry.restored));
    let unused = pending.unused.max(entry.as_ref().map_or(0, |entry| entry.unused));
    let had_window = info.from_window
        || info.own_window
        || info.desk.window
        || pending.had_window
        || entry.as_ref().is_some_and(|entry| entry.had_window);
    let session = Session {
        id: id.to_owned(),
        title,
        app: Some("shell".to_owned()),
        front: resumed.as_ref().map_or(1, |resumed| resumed.front),
        folder: folder.clone(),
        state,
        line: line.clone(),
        kind: SessionKind::Shell,
        window: info.desk.window,
        size: info.size,
        started: info.started,
        active,
        commands: Vec::new(),
        can_queue: false,
        detail: String::new(),
        password: None,
        takes_files: false,
        dark: None,
    };
    let (mail, letters) = mpsc::channel(64);
    let wake = Arc::new(Notify::new());
    let command = resumed.as_ref().and_then(|resumed| Some(resumed.command.as_ref()?.0.as_str()));
    let shell = system::program(info.shell).as_ref().and_then(Shell::of);
    let shell = shell.unwrap_or_else(Shell::login);
    let starts = command.map(|line| shell.split(line).programs());
    hub.add(Live {
        info: session,
        state,
        line,
        ran,
        starts: starts.unwrap_or_default(),
        password: None,
        talk: conversation,
        screen: None,
        mail,
        wake: wake.clone(),
        arrived: Arc::default(),
        dirty: false,
        soon: false,
        unseen: false,
        lookers: Vec::new(),
        hidden,
        hold: Some(client.clone()),
        shell: info.shell,
        program: None,
        phone_stopped: false,
        phone_keys: false,
        typed_below: 0,
        stopped: None,
        phone_typed,
        pressed: (0, String::new()),
        looked: 0,
        closed: 0,
        desk: info.desk,
        number,
        from_window: info.from_window,
        had_window,
        untouched,
        restored,
        unused,
        taken_over: !newcomer,
        asked,
        agent: pending.agent.or_else(|| entry.and_then(|entry| entry.agent)),
        web_apps: Default::default(),
    });
    let cx = Cx::new(hub.clone(), id.to_owned(), client);
    if unlisted {
        // Before the session is kept, which says from then on that these were sent.
        stash::keep_sent(&cx).await;
    }
    cx.take_over_web_apps();
    if let Some(note) = pending.note {
        cx.put("restarted", What::Note { text: note, bad: false });
    }
    if lost {
        let text = "Some of what happened while KalaReach restarted isn't shown here.".to_owned();
        cx.put(format!("lost-{}", now()), What::Note { text, bad: false });
    }
    let start = Start {
        view,
        size: info.size,
        old: if pending.made_here { 0 } else { info.next },
        by_kr: !info.from_window,
        ends_when_left: info.from_window || info.own_window,
        window_late: pending.window_late,
        // One that no window has opened yet is still on its way, also to a main process that has
        // just taken over, as after an update while the windows come up.
        takes_place_in: (info.from_window
            && !restored
            && (newcomer || info.desk.opened == Some(false)))
        .then(|| folder.clone()),
        resumed,
        startup: pending.startup,
    };
    tokio::spawn(Task::new(cx, news, letters, wake, start).run());
    // A window proves that there is a screen. On a Linux desktop the main process can be up long
    // before anybody has signed in at it.
    if info.from_window && !hub.machine().can_show_windows {
        let hub = hub.clone();
        tokio::task::spawn_blocking(move || {
            let can = system::can_open_windows();
            hub.update_machine(|machine| machine.can_show_windows = can);
        });
    }
    true
}

/// A window that opens where a restored session is takes its place, because macOS opens its own
/// windows again after a restart too.
pub(super) async fn replace_restored(hub: &Arc<Hub>, new: &str, folder: &str) {
    if let Some(mail) = hub.unused_restored(folder, new).await {
        let (done, _) = tokio::sync::oneshot::channel();
        let _ = mail.try_send(Mail::Close { done });
    }
}

#[cfg(unix)]
fn forget_dead(id: &str) {
    kr_hold::forget_dead(&paths::session_socket(id));
}

/// The file that stands for the socket, and no pipe: its holder was killed.
#[cfg(windows)]
fn forget_dead(id: &str) {
    let socket = paths::session_socket(id);
    if kr_hold::windows::pipe::Stream::connect(&socket)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    {
        let _ = std::fs::remove_file(socket.with_extension("pipe"));
        let _ = std::fs::remove_file(socket);
    }
}

/// Whether the holder of this session is there, also one that hangs.
pub fn holder_runs(id: &str) -> bool {
    #[cfg(windows)]
    use kr_hold::windows::pipe::Stream;
    #[cfg(unix)]
    use std::os::unix::net::UnixStream as Stream;
    let socket = paths::session_socket(id);
    match Stream::connect(socket.as_path()) {
        Ok(_) => true,
        // Any other error leaves it open, and then nothing may start in its place.
        Err(error) => !matches!(error.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused),
    }
}

/// A name for a conversation whose revisions start from the beginning.
fn epoch() -> String {
    system::random::<8>().iter().map(|byte| format!("{byte:02x}")).collect()
}
