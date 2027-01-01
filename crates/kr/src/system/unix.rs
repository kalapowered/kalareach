// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What macOS and Linux do the same way.

#[cfg(target_os = "linux")]
use super::linux as os;
#[cfg(target_os = "macos")]
use super::mac as os;
use super::{Program, names};
use crate::plugins;
use crate::plugins::apps;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A service may start with room for 256 open files, which is not enough for every session and
/// phone at once. This asks for more.
pub fn room_for_files() {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: both calls only read and write this value.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0 {
            // More than 10240 is refused by macOS.
            limit.rlim_cur = limit.rlim_cur.max(limit.rlim_max.min(8192));
            libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
        }
    }
}

/// Ends a program of the person's own, as a terminal does whose window closes.
pub fn end(program: &Program) -> bool {
    // Its number may be another's by now.
    // SAFETY: no pointers.
    os::args(program.pid) == program.args
        && unsafe { libc::kill(program.pid as libc::pid_t, libc::SIGHUP) } == 0
}

/// The program that leads this process group. A coding agent in the group wins over its leader,
/// so that one that a script or a wrapper runs is found too, and so does a pager, a picker or an
/// editor, which is what the person talks to, as after `git log`, `ls | fzf` or `git commit`.
pub fn program(front: u32) -> Option<Program> {
    let mut members = os::members(front);
    // The leader first, then the oldest, so that the same one is found each time.
    members.sort_unstable_by_key(|pid| (*pid != front, *pid));
    let mut first = None;
    // Of a pager and an editor, the one that the other opened.
    let mut shown: Option<(Program, bool)> = None;
    for &pid in &members {
        let args = os::args(pid);
        let path = match os::exe(pid) {
            Some(path) => path,
            // Linux keeps the file of another person's program to itself. Of those, only one that
            // changes who types is looked for, by the name that it gives itself. It gets no path:
            // nothing may run what another person says is theirs.
            None if args.first().is_some_and(|first| changes_person(Path::new(first))) => {
                PathBuf::new()
            }
            None => continue,
        };
        let (started, name) = (started(pid), names::name(&path, &args));
        let program = Program { pid, started, name, path, args };
        if apps::known(&program).is_some_and(|app| app.program.agent) {
            return Some(program);
        }
        let edits = plugins::is_editor(&program.name);
        let shows = edits || plugins::is_pager(&program.name) || plugins::is_picker(&program);
        if shows && shown.as_ref().is_none_or(|(_, before)| *before != edits) {
            shown = Some((program, edits));
        } else {
            first.get_or_insert(program);
        }
    }
    shown.map(|(program, _)| program).or(first).or_else(|| closed(&members))
}

/// A program whose file may not be asked for, as `ping`'s on Linux, goes by the name that anybody
/// may read. It is in front like any other, and what a phone types for it must not reach the shell.
fn closed(members: &[u32]) -> Option<Program> {
    members.iter().find_map(|&pid| {
        let name = os::called(pid)?;
        // No path: nothing may run what another says is theirs.
        let (started, path) = (started(pid), PathBuf::new());
        Some(Program { pid, started, name, path, args: os::args(pid) })
    })
}

fn started(pid: u32) -> u64 {
    kr_hold::started(pid).unwrap_or_default()
}

/// A picker that a key of the shell's own line has opened. It runs in the shell's group, so it never
/// comes to the front by itself.
pub fn picking(shell: u32) -> Option<Program> {
    os::members(shell)
        .into_iter()
        .filter(|&pid| pid != shell)
        .find_map(|pid| process(pid).filter(plugins::is_picker))
}

/// The copies of itself that a shell has beside it and that it knows nothing about, because the one
/// that began them has ended. Some prompts keep a few for as long as the shell runs, which work out
/// what they show. A loop that somebody puts into the background is a copy too, and the shell's own.
pub fn copies(shell: u32) -> Vec<kr_hold::Program> {
    let what = |pid| Some((os::exe(pid)?, os::args(pid)));
    let Some(own) = what(shell) else { return Vec::new() };
    let mut members = kr_hold::members(shell).unwrap_or_default();
    members.retain(|one| {
        one.pid != shell && one.parent != shell && what(one.pid).as_ref() == Some(&own)
    });
    members.iter().map(|one| kr_hold::Program { pid: one.pid, started: one.started }).collect()
}

/// Whether nothing runs beside a shell but these copies of it and what they have started. Not where
/// that can't be told.
pub fn only_copies(shell: u32, copies: &[kr_hold::Program]) -> bool {
    if copies.is_empty() {
        return false;
    }
    let Some(members) = kr_hold::members(shell) else { return false };
    let find = |pid| members.iter().find(|one| one.pid == pid);
    let is_copy = |one: &kr_hold::Member| {
        copies.contains(&kr_hold::Program { pid: one.pid, started: one.started })
    };
    // Up to the shell, or to one outside that took over what was left behind.
    let above = |one: &&kr_hold::Member| find(one.parent).filter(|one| one.pid != shell);
    let belongs = |one| std::iter::successors(Some(one), above).take(members.len()).any(is_copy);
    find(shell).is_some() && members.iter().filter(|one| one.pid != shell).all(belongs)
}

/// Ends a shell as a terminal does whose window closes, and makes sure of it, but touches nothing
/// else that runs in its session.
pub fn end_shell(shell: &Program) {
    let (pid, was) = (shell.pid, shell.started);
    // Its number may be another's by now.
    let send = move |signal| {
        if started(pid) == was {
            // SAFETY: no pointers.
            unsafe { libc::kill(pid as libc::pid_t, signal) };
        }
    };
    send(libc::SIGHUP);
    // A stopped one has to run to hear it.
    send(libc::SIGCONT);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(3)).await;
        send(libc::SIGKILL);
    });
}

/// Whether a program with shells of its own inside runs in this group, which in the start file of
/// some shells is the shell's own.
pub fn has_panes(group: u32) -> bool {
    let has = |pid| process(pid).is_some_and(|program| plugins::has_panes(&program.name));
    os::members(group).into_iter().any(has)
}

/// This one process, whatever leads its group.
pub fn process(pid: u32) -> Option<Program> {
    let (path, args) = (os::exe(pid)?, os::args(pid));
    Some(Program { pid, started: started(pid), name: names::name(&path, &args), path, args })
}

/// Whether two programs belong to the same terminal, as a wrapper and what it starts do. What runs
/// in a pane has one of its own.
pub fn same_terminal(one: u32, other: u32) -> bool {
    // SAFETY: no pointers.
    let of = |pid: u32| unsafe { libc::getsid(pid as libc::pid_t) };
    of(one) > 0 && of(one) == of(other)
}

/// The group that a process is in.
pub fn group(pid: u32) -> Option<u32> {
    // SAFETY: no pointers.
    let group = unsafe { libc::getpgid(pid as libc::pid_t) };
    u32::try_from(group).ok()
}

/// True while the process runs or is suspended.
pub fn alive(pid: u32) -> bool {
    // Another person's program hides its file, but not its command line.
    os::exe(pid).is_some() || !os::args(pid).is_empty()
}

fn changes_person(program: &Path) -> bool {
    let name = program.file_name().unwrap_or_default().to_string_lossy();
    plugins::for_command(&name).is_some_and(|one| one.program.as_somebody)
}

/// The folder that a process is in.
pub fn folder_of(pid: u32) -> Option<PathBuf> {
    os::cwd(pid)
}

/// What `command` starts is on its own: off this terminal, whose end doesn't end it and which
/// never asks about it, and nobody's child, so nobody has to wait for it, also after this process
/// has become the next version. `spawn` and then `wait` is all there is to do.
pub fn on_its_own(command: &mut std::process::Command) {
    // SAFETY: setsid, fork and _exit are safe to call between fork and exec.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(command, || {
            libc::setsid();
            match libc::fork() {
                -1 => Err(std::io::Error::last_os_error()),
                0 => Ok(()),
                _ => libc::_exit(0),
            }
        });
    }
}

/// Whether this process was put on its own like that: what led its session ended at once. A service
/// of systemd leads its own, one of launchd is in launchd's, and what somebody runs in a terminal
/// has the shell there.
pub fn is_on_its_own() -> bool {
    // SAFETY: plain system calls. Signal 0 only asks whether the process is there.
    let asked = unsafe { libc::kill(libc::getsid(0), 0) };
    asked == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// The person's own shell.
pub fn login_shell() -> PathBuf {
    // The account's record, because a service has no SHELL or an old one.
    let account = kr_hold::user().map(|user| user.shell);
    let shell = account
        .filter(|shell| shell.is_file())
        .or_else(|| std::env::var_os("SHELL").map(PathBuf::from).filter(|shell| shell.is_file()));
    shell.unwrap_or_else(|| PathBuf::from("/bin/sh"))
}

/// Forgets what was typed and not read yet, so that it can't answer a question that comes now.
pub fn forget_typed() {
    // SAFETY: tcflush takes a descriptor and a constant; on anything but a terminal it fails.
    unsafe { libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH) };
}

/// Only this person can read or change it.
pub fn make_private(path: &Path) -> std::io::Result<()> {
    let mode = if path.is_dir() { 0o700 } else { 0o600 };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// Makes this folder, and what is missing above it, for this person alone from the first moment.
pub fn private_folder(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path)
}

/// A file that is only added to, such as a log, for this person alone from the first moment.
pub fn append_private(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::File::options().create(true).append(true).mode(0o600).open(path)
}

/// Moves `new` over `path` and notes the move on disk, so that a power cut can't undo it.
pub fn replace(new: &Path, path: &Path) -> std::io::Result<()> {
    std::fs::rename(new, path)?;
    // The move is done either way, so a folder that can't be synced is no reason to say it failed.
    if let Some(folder) = path.parent()
        && let Err(error) = std::fs::File::open(folder).and_then(|folder| folder.sync_all())
    {
        tracing::warn!("couldn't sync {}: {error}", folder.display());
    }
    Ok(())
}

/// Bytes that nobody can guess.
pub fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut bytes))
        .expect("/dev/urandom can be read");
    bytes
}

/// How a terminal that doesn't show what is typed into it takes it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Unshown {
    /// In whole lines, as programs read a password.
    Lines,
    /// Key by key, with Enter still arriving as a new line. A password can be asked for like this,
    /// with a star for each letter. So may a shell read at its prompt, and much else that draws what
    /// is typed itself, so this alone says nothing.
    Keys,
}

/// What the terminal is set to now. None when it can't be asked.
fn set_to(tty: &str) -> Option<libc::termios> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK);
    let line = options.open(tty).ok()?;
    // SAFETY: termios is plain data, and the call gets a pointer to one.
    let mut now: libc::termios = unsafe { std::mem::zeroed() };
    (unsafe { libc::tcgetattr(line.as_raw_fd(), &mut now) } == 0).then_some(now)
}

pub fn modes(tty: &str) -> Option<super::Modes> {
    let now = set_to(tty)?;
    let on = |bit| now.c_lflag & bit != 0;
    Some(super::Modes { lines: on(libc::ICANON), echo: on(libc::ECHO) })
}

/// Whether a line editor has the terminal, as at a shell's prompt: each key comes at once, and Enter
/// as itself or, in zsh, in place of Ctrl+J. A program that waits for any key leaves both as they
/// were.
pub fn edits(tty: &str) -> Option<bool> {
    let now = set_to(tty)?;
    let own_enter = now.c_iflag & libc::ICRNL == 0 || now.c_iflag & libc::INLCR != 0;
    Some(now.c_lflag & libc::ICANON == 0 && own_enter)
}

/// Whether the terminal keeps what is typed until a line ends. A look that fails counts as yes.
pub fn line_mode(tty: &str) -> bool {
    modes(tty).is_none_or(|now| now.lines)
}

/// None while what is typed shows, and for a program that takes the keys raw.
pub fn unshown(tty: &str) -> Option<Unshown> {
    let now = set_to(tty)?;
    if now.c_lflag & libc::ECHO != 0 {
        return None;
    }
    if now.c_lflag & libc::ICANON != 0 {
        return Some(Unshown::Lines);
    }
    let lines_end = now.c_lflag & libc::ISIG != 0
        && now.c_iflag & libc::ICRNL != 0
        && now.c_oflag & libc::OPOST != 0;
    lines_end.then_some(Unshown::Keys)
}

/// Whether this process is a `kr main`. An emulator, as for a container of another kind of
/// processor, stands before it.
pub fn is_main(pid: u32) -> bool {
    let kr = |word: &str| Path::new(word).file_name().is_some_and(|name| name == "kr");
    os::args(pid).windows(2).any(|words| kr(&words[0]) && words[1] == "main")
}

/// A process of the group in front, also one whose file is hidden from us. In a pipeline it need
/// not be the first, which may be over.
pub fn member(front: u32) -> Option<u32> {
    let mut members = os::members(front);
    members.sort_unstable_by_key(|pid| (*pid != front, *pid));
    members.into_iter().find(|pid| alive(*pid))
}

/// A program that asks for a password is in front and reads itself: it has started nothing yet.
/// What it runs later may have the terminal the same way, and that is no question for a password.
pub fn password_asked(front: u32) -> bool {
    os::all(front).into_iter().any(|pid| {
        let name = names::name(&os::exe(pid).unwrap_or_default(), &os::args(pid));
        plugins::for_command(&name).is_some_and(|one| one.program.asks_password)
            && os::childless(pid)
    })
}
