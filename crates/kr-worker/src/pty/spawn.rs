//! Starting the root shell on a Unix terminal without reading a path once the start is admitted.
//!
//! A start can be held to a moment: past it, no process is created. That is only as true as what
//! stands between the last look at the clock and the process. A look at the directory by name
//! after the last admission would let a directory that went in between run the shell somewhere
//! nobody chose, and a look that waited on a mount would carry the start past its moment. So the
//! directory is opened here, before the clock is read, and the shell is started in the directory
//! that was opened: the child changes into the descriptor, and no path is read between the last
//! admission and the process.
//!
//! A directory that does not open fails the start, whatever the reason: a missing name, a file, a
//! name under a file, a mount that does not answer. The shell is never started in the account's
//! home directory instead, which nobody named and where the host has no record of the session.
//!
//! The program is not looked at before the start: the operating system looks it up as it runs it,
//! and a program that cannot be run is reported by the start, as an error of the process that
//! would have run it.
//!
//! The shell is to have the terminal and nothing else of the worker's descriptors. Every descriptor
//! the child holds is marked to close when the shell is run ([`kr_ipc::inheritance`]), found in the
//! child itself at the moment it is made, so that nothing the worker opened, whenever and above
//! whatever limit, is missed. Where the system cannot give the list, the start fails; only a Unix
//! system this does not ship on is walked as far as its soft limit instead, and says so where it
//! is.

#![expect(
    unsafe_code,
    reason = "running code in the child between the fork and the exec has no safe form"
)]

use std::os::fd::OwnedFd;
use std::os::unix::process::CommandExt as _;

use super::{ShellCommand, directory};

/// What a start reads from the file system, read before the start is admitted.
#[derive(Debug)]
pub(super) struct Reads {
    /// Whether the directory the command names was there.
    named_is_there: bool,
    /// The directory the shell starts in: the named one, opened, or why it did not open. The
    /// start fails with the reason; no other directory takes its place.
    opened: std::io::Result<OwnedFd>,
    /// What the child needs to find its descriptors, made here because the child cannot make it.
    room: kr_ipc::inheritance::TableRoom,
}

impl Reads {
    /// Opens the directory `command` names. A directory that does not open is kept with the words
    /// that say why, for the start to fail with; `named_is_there` tells one that is not there from
    /// one that is there and cannot be entered.
    pub(super) fn read(command: &ShellCommand) -> Self {
        let named = std::path::Path::new(&command.cwd);
        let opened = match directory::refuse_a_name_with_a_nul(&command.cwd) {
            Ok(()) => open_directory(named).map_err(directory::why_it_does_not_open),
            Err(refusal) => Err(refusal),
        };
        let named_is_there = opened.is_ok() || named.is_dir();
        Self {
            named_is_there,
            opened,
            room: kr_ipc::inheritance::TableRoom::make(),
        }
    }

    /// Whether the directory the command names was there.
    pub(super) const fn named_is_there(&self) -> bool {
        self.named_is_there
    }
}

/// Opens a directory for the one thing the start does with it, which is to enter it.
///
/// Entering a directory needs the right to search it and not the right to list it, so it is not
/// opened for reading: a directory that can be entered and not listed is one a shell can start in.
fn open_directory(path: &std::path::Path) -> std::io::Result<OwnedFd> {
    #[cfg(target_os = "linux")]
    let open = rustix::fs::OFlags::PATH;
    #[cfg(target_vendor = "apple")]
    let open = rustix::fs::OFlags::from_bits_retain(libc::O_SEARCH as _);
    #[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
    let open = rustix::fs::OFlags::RDONLY;
    let directory = rustix::fs::open(
        path,
        open | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )?;
    // A descriptor opened for the path alone needs no right to search the directory, and the
    // child's change into it would fail later, in the child, with an error that names no
    // directory. The right is asked of the system here, before any process exists. The plain
    // check is made, which goes by the real ids: the worker is not a set-user-id program, so they
    // are the ids the child's change into the directory goes by. The check by the effective ids
    // is a newer system call (Linux 5.8), which a filter of system calls may refuse outright and
    // so fail every start.
    #[cfg(target_os = "linux")]
    rustix::fs::accessat(
        &directory,
        ".",
        rustix::fs::Access::EXEC_OK,
        rustix::fs::AtFlags::empty(),
    )?;
    Ok(directory)
}

/// Starts `command` on `terminal` in `directory`, as a session leader with the terminal for its
/// controlling terminal, and with nothing of the worker's descriptors but the terminal.
///
/// # Errors
///
/// Returns the operating system's error when the directory could not be opened, or the process
/// could not be started, a program that cannot be run included.
pub(super) fn start(
    terminal: &OwnedFd,
    reads: Reads,
    command: &ShellCommand,
    session_procs: Option<OwnedFd>,
) -> std::io::Result<std::process::Child> {
    let directory = reads.opened?;
    let mut room = reads.room;
    let mut process = std::process::Command::new(&command.program);
    process
        .args(&command.arguments)
        .env_clear()
        .envs(
            command
                .environment
                .iter()
                .map(|(name, value)| (name, value)),
        )
        .stdin(terminal.try_clone()?)
        .stdout(terminal.try_clone()?)
        .stderr(terminal.try_clone()?);
    // SAFETY: the closure runs in the child between the fork and the exec, which in a process with
    // other threads allows only what is safe to call from a signal handler. It calls system calls
    // and nothing that allocates or takes a lock, and it touches nothing the parent's threads hold.
    unsafe {
        process.pre_exec(move || {
            // Into the session's control group before anything of the shell runs, so that every
            // process the shell starts is born in it. A refusal is not a failed start: the group
            // is checked once the process exists, and a shell outside it leaves the session on the
            // boundary it had without one.
            if let Some(procs) = &session_procs {
                let _ = rustix::io::write(procs, b"0");
            }
            // Nothing the worker ignores or blocks is ignored or blocked in the shell.
            for signal in [
                libc::SIGCHLD,
                libc::SIGHUP,
                libc::SIGINT,
                libc::SIGQUIT,
                libc::SIGTERM,
                libc::SIGALRM,
            ] {
                libc::signal(signal, libc::SIG_DFL);
            }
            let mut none = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
            libc::sigemptyset(none.as_mut_ptr());
            libc::sigprocmask(libc::SIG_SETMASK, none.as_ptr(), std::ptr::null_mut());

            // A session of its own, and the terminal on standard input as its controlling one.
            rustix::process::setsid()?;
            // SAFETY: descriptor 0 is the terminal, which the standard library has put there
            // before this runs, and it stays open for the whole of the closure.
            let standard_input = std::os::fd::BorrowedFd::borrow_raw(0);
            rustix::process::ioctl_tiocsctty(standard_input)?;
            // The directory that was opened, not a path to it.
            rustix::process::fchdir(&directory)?;
            kr_ipc::inheritance::mark_close_on_exec(&mut room)
        });
    }
    #[cfg(feature = "testing")]
    kr_ipc::testing::created::note_here("shell", &process);
    process.spawn()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KR-REQ-14.32: a directory that does not open is not replaced by the home directory the
    /// environment names: a missing name, a file, a name under a file and a name with a NUL
    /// character in it each leave the start without a directory, and a directory that is there
    /// opens.
    #[test]
    fn a_directory_that_does_not_open_is_not_replaced_by_the_home_directory() {
        let host = kr_ipc::testing::TempHost::create();
        let home = host.root().join("home");
        std::fs::create_dir(&home).expect("the home directory");
        let file = host.root().join("a-file");
        std::fs::write(&file, b"a file\n").expect("a file");
        let mut command = crate::testing::posix_script("exit 0");
        command
            .environment
            .push(("HOME".to_owned(), home.display().to_string()));
        for (what, named, kind) in [
            (
                "a missing name",
                host.root().join("not-there"),
                std::io::ErrorKind::NotFound,
            ),
            ("a file", file.clone(), std::io::ErrorKind::NotADirectory),
            (
                "a name under a file",
                file.join("inside"),
                std::io::ErrorKind::NotADirectory,
            ),
            (
                "a NUL after a directory that is there",
                std::path::PathBuf::from(format!("{}\0not-there", home.display())),
                std::io::ErrorKind::InvalidInput,
            ),
        ] {
            command.cwd = named.display().to_string();
            let reads = Reads::read(&command);
            assert!(!reads.named_is_there(), "{what}");
            let refused = reads
                .opened
                .expect_err(&format!("{what} leaves the start without a directory"));
            assert_eq!(refused.kind(), kind, "{what}");
        }
        command.cwd = host.root().display().to_string();
        let there = Reads::read(&command);
        assert!(there.named_is_there());
        assert!(there.opened.is_ok(), "a directory that is there opens");
    }
}
