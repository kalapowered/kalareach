//! Starting the root shell on a Unix terminal without reading a path once the start is admitted.
//!
//! A start can be held to a moment: past it, the root shell's process is not created. That is only
//! as true as what stands between the last look at the clock and the process. A look at the
//! directory by name after the last admission would let a directory that went in between run the
//! shell somewhere nobody chose, and a look that waited on a mount would carry the start past its
//! moment. So the directory is opened here, before the clock is read, and the shell is started in
//! the directory that was opened: the child changes into the descriptor, and no path is read
//! between the last admission and the process.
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
use crate::inheriting::StartGuard;

/// What a start reads from the file system, read before the start is admitted.
#[derive(Debug)]
pub(super) struct Reads {
    /// Whether the directory the command names was there.
    named_is_there: bool,
    /// The directory the shell starts in: the named one, opened, or why it did not open. The
    /// start fails with the reason; no other directory takes its place.
    opened: std::io::Result<OwnedFd>,
    /// The identities of the opened directory and of every directory above it, nearest first, or
    /// why they could not be read. It is kept apart from `opened`: a climb that stops is not a
    /// directory that did not open. It is read only when the command carries the chain the
    /// directory is expected to have, and only from a directory that opened.
    climbed: Option<Result<Vec<kr_transfer::ObjectIdentity>, kr_transfer::ChainStop>>,
    /// What the child needs to find its descriptors, made here because the child cannot make it.
    room: kr_ipc::inheritance::TableRoom,
}

impl Reads {
    /// Opens the directory `command` names, and reads the chain above it when the command carries
    /// the chain it is expected to have. A directory that does not open is kept with the words
    /// that say why, for the start to fail with; `named_is_there` tells one that is not there from
    /// one that is there and cannot be entered.
    pub(super) fn read(command: &ShellCommand) -> Self {
        let named = std::path::Path::new(&command.cwd);
        let opened = match directory::refuse_a_name_with_a_nul(&command.cwd) {
            Ok(()) => {
                kr_transfer::open_start_directory(named).map_err(directory::why_it_does_not_open)
            }
            Err(refusal) => Err(refusal),
        };
        #[cfg(test)]
        after_the_open(named);
        let climbed = match (&command.expected_start, &opened) {
            (Some(_), Ok(held)) => Some(
                kr_transfer::dir_from_descriptor(held)
                    .map_err(|_| kr_transfer::ChainStop::NothingOpens)
                    .and_then(kr_transfer::identity_chain_from)
                    .map(|chain| chain.identities().to_vec()),
            ),
            _ => None,
        };
        let named_is_there = opened.is_ok() || named.is_dir();
        Self {
            named_is_there,
            opened,
            climbed,
            room: kr_ipc::inheritance::TableRoom::make(),
        }
    }

    /// The chain of the opened directory, or why it could not be read, when there was a chain to
    /// hold it to and the directory opened.
    pub(super) const fn climbed(
        &self,
    ) -> Option<&Result<Vec<kr_transfer::ObjectIdentity>, kr_transfer::ChainStop>> {
        self.climbed.as_ref()
    }

    /// Whether the directory the command names was there.
    pub(super) const fn named_is_there(&self) -> bool {
        self.named_is_there
    }
}

/// What a unit case does between the open of the start and anything read above it.
#[cfg(test)]
type AfterTheOpen = Box<dyn FnMut(&std::path::Path)>;

#[cfg(test)]
thread_local! {
    /// What a unit case does on its own thread between the open of the start and anything read
    /// above it, given the name the start was opened by. It runs once.
    static AFTER_THE_OPEN: std::cell::RefCell<Option<AfterTheOpen>> =
        const { std::cell::RefCell::new(None) };
}

/// Runs the hook a unit case set for this thread, if any.
#[cfg(test)]
fn after_the_open(named: &std::path::Path) {
    let taken = AFTER_THE_OPEN.with(|slot| slot.borrow_mut().take());
    if let Some(mut hook) = taken {
        hook(named);
    }
}

/// Makes the unit case on this thread do `act` between the open of a start and anything read above
/// it, once, as the tree changes in the moment a real race would change it.
#[cfg(test)]
pub(super) fn between_the_open_and_the_climb(act: impl FnMut(&std::path::Path) + 'static) {
    AFTER_THE_OPEN.with(|slot| *slot.borrow_mut() = Some(Box::new(act)));
}

/// Starts `command` on `terminal` in `directory`, as a session leader with the terminal for its
/// controlling terminal, and with nothing of the worker's descriptors but the terminal. The caller
/// holds the start lock, which `_guard` shows.
///
/// # Errors
///
/// Returns the operating system's error when the directory could not be opened, or the process
/// could not be started, a program that cannot be run included.
pub(super) fn start(
    _guard: &StartGuard,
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
