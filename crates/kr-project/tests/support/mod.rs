//! What the project tests build their repositories out of.
//!
//! Everything here lives on the internal disk: the host tree, the repositories, the journal and
//! the sentinel directory. A repository is built with plain installed Git, deliberately *not*
//! through the restricted profile, because the profile refuses the subcommands a fixture needs
//! (`add`, `commit`) and that refusal is itself one of the things under test.

// Each test binary compiles this module on its own and uses the part of it that it needs, so a
// helper another binary uses is dead code from this one's point of view.
#![allow(dead_code)]

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use kr_ipc::testing::TempHost;
use kr_project::ProjectService;
use kr_project::credential::{BrokerRegistry, OS_SECRET_STORE};

/// Fails the test unless nothing at all is at the path, and says what it found instead.
///
/// `Path::exists` answers false when the platform would not say — a permission failure anywhere
/// along the path reads exactly like an absence — and it follows a link, so a name whose target is
/// gone reads as absent although the name is still there. An assertion that something was removed
/// has to distinguish those, so this asks about the name itself and accepts only its plain absence.
///
/// # Panics
///
/// Panics when something is at the path, and when the platform will not say whether anything is.
pub fn assert_absent(path: &Path, what: &str) {
    match std::fs::symlink_metadata(path) {
        Ok(found) => panic!(
            "{what}: {} still holds {:?}",
            path.display(),
            found.file_type()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!(
            "{what}: whether {} is there could not be established: {error}",
            path.display()
        ),
    }
}

/// Makes a staging directory the way this host makes one: owner-only, with a tree inside.
///
/// A daemon that died leaves the directory it made, and it made it so that no other account can
/// change it, which is what lets a later removal show that what is inside is only what it staged.
/// A test that puts one back makes it the same way.
///
/// # Panics
///
/// Panics when the directory or its tree cannot be made.
#[cfg(unix)]
pub fn staging_directory(path: &Path) {
    use std::os::unix::fs::DirBuilderExt as _;

    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(path)
        .unwrap_or_else(|error| panic!("{} could not be made: {error}", path.display()));
    std::fs::create_dir(path.join("tree")).unwrap_or_else(|error| {
        panic!("the tree in {} could not be made: {error}", path.display())
    });
}

/// Returns the names one directory holds, sorted, and fails the test on anything it could not read.
///
/// A listing that turns a failure into an empty list is a listing that says "there is nothing here"
/// when it means "I could not look", and an assertion built on it then passes for the wrong reason.
/// Every error is the test's answer: the directory could not be opened, or one entry could not be
/// read, and either way what is in there is not established.
///
/// # Panics
///
/// Panics when the directory or any entry in it cannot be read.
#[must_use]
pub fn names_in(directory: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("{} could not be read: {error}", directory.display()));
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.unwrap_or_else(|error| {
            panic!(
                "an entry of {} could not be read: {error}",
                directory.display()
            )
        });
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    names
}

/// The same, where an absent directory is a valid answer and nothing else is.
///
/// The name is asked about before the directory is read, because reading one follows a link: a
/// link whose target is gone answers "not found", and a listing built on that reports an empty
/// directory although the name is there and something may well have written through it.
///
/// # Panics
///
/// Panics when the name holds anything other than a directory, and when the directory or any entry
/// in it cannot be read.
#[must_use]
pub fn names_in_if_any(directory: &Path) -> Vec<String> {
    match std::fs::symlink_metadata(directory) {
        Ok(found) if found.is_dir() => names_in(directory),
        Ok(found) => panic!(
            "{} is {:?} rather than a directory",
            directory.display(),
            found.file_type()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!(
            "whether {} is there could not be established: {error}",
            directory.display()
        ),
    }
}

/// The fixture document the restricted-profile tests are built from.
#[must_use]
pub fn fixture_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/project")
        .canonicalize()
        .expect("the fixture directory is beside the crate")
}

/// Reads `fixtures/project/restricted-profile.json`.
#[must_use]
pub fn restricted_profile_fixture() -> serde_json::Value {
    let path = fixture_path().join("restricted-profile.json");
    let text = std::fs::read_to_string(&path).expect("the restricted-profile fixture is readable");
    serde_json::from_str(&text).expect("the restricted-profile fixture is one JSON document")
}

/// A host tree with the project service open on it.
///
/// Its directories are under the platform's temporary directory, which is on the internal disk, so
/// nothing a test starts reaches the workspace.
pub struct Fixture {
    service: ProjectService,
    work: tempfile::TempDir,
    // Declared last: the directory is removed after every field above has let go of its files.
    host: TempHost,
}

impl Fixture {
    /// Opens a fresh host and service.
    #[must_use]
    pub fn create() -> Self {
        let host = TempHost::create();
        let service = ProjectService::open(&host.environment()).expect("the project service opens");
        let work = tempfile::TempDir::new().expect("a working directory on the internal disk");
        Self {
            host,
            service,
            work,
        }
    }

    /// Opens a fresh host whose credential brokers are the ones a test supplies.
    #[must_use]
    pub fn with_brokers(brokers: BrokerRegistry) -> Self {
        let mut fixture = Self::create();
        fixture.service.set_brokers(brokers);
        fixture
    }

    /// Runs something between the reading of a repository's configuration and each Git child.
    pub fn interpose(&mut self, interposition: kr_project::git::Interposition) {
        self.service.interpose(interposition);
    }

    /// Runs something when a destination holds a repository the service published and nothing of
    /// it has been read yet.
    pub fn after_publication(&mut self, act: std::sync::Arc<dyn Fn() + Send + Sync>) {
        self.service.after_publication(act);
    }

    /// Runs something immediately before a reconciliation reads or removes anything beneath its
    /// location.
    pub fn before_reconciling(&mut self, act: std::sync::Arc<dyn Fn() + Send + Sync>) {
        self.service.before_reconciling(act);
    }

    /// Returns the service.
    #[must_use]
    pub const fn service(&self) -> &ProjectService {
        &self.service
    }

    /// Returns the host tree, so a test can reopen the service on the same environment.
    #[must_use]
    pub const fn host(&self) -> &TempHost {
        &self.host
    }

    /// Reopens the service on the same environment, the way a replacement daemon does.
    #[must_use]
    pub fn reopen(&self) -> ProjectService {
        ProjectService::open(&self.host.environment()).expect("a replacement service opens")
    }

    /// Returns the directory repositories are built in.
    #[must_use]
    pub fn work(&self) -> &Path {
        self.work.path()
    }

    /// Returns the environment this host owns.
    #[must_use]
    pub fn environment_id(&self) -> kr_protocol::ids::EnvironmentId {
        self.host.environment_id()
    }
}

/// What the fixture saw start: each Git invocation as a person reads it, and the directory it ran
/// in.
pub type Started = std::sync::Arc<std::sync::Mutex<Vec<(String, PathBuf)>>>;

/// Makes the fixture list every Git invocation, with the directory it is about to start in.
pub fn watching_git(fixture: &mut Fixture) -> Started {
    let started = Started::default();
    let seen = std::sync::Arc::clone(&started);
    fixture.interpose(kr_project::git::Interposition::new(std::sync::Arc::new(
        move |described: &str, directory: &Path, _: &Path| {
            seen.lock()
                .expect("the list is held")
                .push((described.to_owned(), directory.to_path_buf()));
        },
    )));
    started
}

/// Returns true when a Git invocation started in `directory`, and forgets what was listed.
pub fn git_started_in(started: &Started, directory: &Path) -> bool {
    git_ran_in(started, directory, "git")
}

/// Returns true when a Git invocation whose description starts with `described` started in
/// `directory`, and forgets what was listed.
pub fn git_ran_in(started: &Started, directory: &Path, described: &str) -> bool {
    let listed = std::mem::take(&mut *started.lock().expect("the list is held"));
    listed
        .iter()
        .any(|(what, at)| at == directory && what.starts_with(described))
}

/// A broker whose programs are the ones installed Git ships with.
///
/// The tests that clone over a network transport need a broker, and what makes one approved is
/// that its programs are in Git's own helper directory. A host without them says so rather than
/// failing a test for the wrong reason.
#[must_use]
pub fn installed_broker() -> BrokerRegistry {
    let git = kr_project::git::GitProgram::discover().expect("installed Git");
    BrokerRegistry::discover(&git)
}

/// A broker with both programs named, for a test that never reaches either.
#[must_use]
pub fn named_broker() -> BrokerRegistry {
    let git = kr_project::git::GitProgram::discover().expect("installed Git");
    BrokerRegistry::from_brokers(vec![BrokerRegistry::broker(
        OS_SECRET_STORE,
        Some(git.exec_path().join("git-credential-cache")),
        Some(std::path::PathBuf::from("/usr/bin/ssh")),
    )])
}

/// A broker that lends an ssh program and no credential helper, which is the ordinary Linux host.
///
/// Git ships `git-credential-osxkeychain` on Apple platforms and `git-credential-libsecret` is a
/// separate package on most Linux distributions, so a host that has ssh and no credential helper is
/// the common case rather than a contrived one.
#[must_use]
pub fn broker_without_a_credential_helper() -> BrokerRegistry {
    BrokerRegistry::from_brokers(vec![BrokerRegistry::broker(
        OS_SECRET_STORE,
        None,
        Some(std::path::PathBuf::from("/usr/bin/ssh")),
    )])
}

/// Runs installed Git directly, for building a fixture.
///
/// No user or system configuration is read, so a signing key or a template directory in the
/// operator's own files cannot change what a fixture is.
///
/// # Panics
///
/// Panics when the invocation fails, which in a test means the fixture could not be built.
pub fn git_raw<I, S>(directory: &Path, arguments: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let arguments: Vec<std::ffi::OsString> = arguments
        .into_iter()
        .map(|argument| argument.as_ref().to_owned())
        .collect();
    let output = plain_git(directory, &arguments, &[]);
    assert!(
        output.status.success(),
        "git {arguments:?} in {} failed: {}",
        directory.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Runs installed Git directly, as [`git_raw`] does, and returns what it did whether or not it
/// succeeded.
///
/// `environment` is added to the fixture's own: a test that needs a variable on the plain Git's
/// command, and only there, names it here. Standard output is a pipe, so Git pages nothing.
///
/// # Panics
///
/// Panics when installed Git cannot be started.
#[must_use]
pub fn plain_git(
    directory: &Path,
    arguments: &[std::ffi::OsString],
    environment: &[(&str, &OsStr)],
) -> std::process::Output {
    Command::new("git")
        .arg("-C")
        .arg(directory)
        .arg("-c")
        .arg("user.name=KalaReach Fixture")
        .arg("-c")
        .arg("user.email=fixture@example.invalid")
        .arg("-c")
        .arg("commit.gpgSign=false")
        .arg("-c")
        .arg("init.defaultBranch=main")
        // A fixture builds a submodule from a path on this machine, which is the transport Git
        // refuses by default. Nothing here reaches a network.
        .arg("-c")
        .arg("protocol.file.allow=always")
        .args(arguments)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .env("LC_ALL", "C")
        .envs(environment.iter().copied())
        .output()
        .expect("installed Git runs")
}

/// What a program did on a terminal of its own.
#[cfg(unix)]
pub struct TerminalRun {
    /// Its exit code, or nothing when a signal ended it.
    pub status: Option<i32>,
    /// Everything it wrote to the terminal.
    pub terminal: String,
    /// Everything it wrote to its standard error.
    pub stderr: String,
}

/// Opens the master end of a pseudo-terminal, close-on-exec, so that a program this process starts
/// does not inherit it on the targets named below.
///
/// A copy of that end in another process keeps the terminal open after the program that wrote to it
/// has ended, and tests start programs on several threads at once. So the end is opened with its
/// close-on-exec flag already set, in one call, wherever the target has a call that takes it: Linux,
/// FreeBSD and NetBSD take the flag in `posix_openpt`, and macOS has no flag there but opens the
/// same device that `posix_openpt` opens, with the flag, as a plain file. On any other target the
/// flag is set by a call right after the open, and a program that another thread starts between the
/// two calls keeps a copy of the end; such a copy cannot make a run wait, since a run reads its own
/// end and has a limit, and it only keeps the terminal allocated while that program lives.
///
/// # Panics
///
/// Panics when the terminal cannot be made, or when its end is not close-on-exec afterwards.
#[cfg(unix)]
#[must_use]
pub fn open_terminal_master() -> rustix::fd::OwnedFd {
    use rustix::io::{FdFlags, fcntl_getfd};
    use rustix::pty::{grantpt, unlockpt};

    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "netbsd"
    ))]
    let master = {
        use rustix::pty::{OpenptFlags, openpt};

        openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)
            .expect("a pseudo-terminal can be opened")
    };
    #[cfg(target_vendor = "apple")]
    let master = {
        use rustix::fs::{Mode, OFlags};

        rustix::fs::open(
            "/dev/ptmx",
            OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .expect("a pseudo-terminal can be opened")
    };
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "netbsd",
        target_vendor = "apple"
    )))]
    let master = {
        use rustix::pty::{OpenptFlags, openpt};

        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)
            .expect("a pseudo-terminal can be opened");
        rustix::io::fcntl_setfd(&master, FdFlags::CLOEXEC)
            .expect("the terminal's own end is made close-on-exec");
        master
    };
    assert!(
        fcntl_getfd(&master)
            .expect("the terminal's descriptor flags are read")
            .contains(FdFlags::CLOEXEC),
        "the terminal's own end is close-on-exec, so no program that a test starts holds it open"
    );
    grantpt(&master).expect("the terminal's other end is granted");
    unlockpt(&master).expect("the terminal's other end is unlocked");
    master
}

/// Makes reads of `end` return at once, with nothing, when it has nothing to give yet.
///
/// # Panics
///
/// Panics when the descriptor's flags cannot be read or set.
#[cfg(unix)]
fn make_nonblocking(end: &rustix::fd::OwnedFd) {
    use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};

    let flags = fcntl_getfl(end).expect("the descriptor's status flags are read");
    fcntl_setfl(end, flags | OFlags::NONBLOCK).expect("the descriptor is made non-blocking");
}

/// About the most that one call of [`take_what_is_there`] takes from an end (see there for the
/// exact bound), so that a program that writes without end gives the loop its turn between two
/// calls and the loop can read its limits.
#[cfg(unix)]
pub const READ_SLICE: usize = 64 * 1024;

/// Reads what `end` holds now into `into`, about one [`READ_SLICE`] of it, and says whether `end`
/// has reached its own end. The call reads in chunks of 4 KiB and stops once it has taken a slice,
/// so after short reads it can take up to one slice plus one chunk less a byte. A call that stops at
/// the slice has not reached the end, and the caller comes back for the rest after it has read its
/// limits. What `into` keeps is not capped: it grows with what the program writes until a limit is
/// reached.
///
/// The case of the read slice shows the bound of one call, over a file. No case shows the loop
/// reading its limits between two slices, because a shell cannot write faster than the loop reads.
///
/// The end is the one the other side's closing gives: a terminal whose other end is closed, or a
/// pipe whose writers are all gone. Linux answers a read of a terminal whose other end has gone with
/// an I/O error, and macOS with a read of nothing.
///
/// # Errors
///
/// Fails when the read fails for a reason other than having nothing to read yet.
#[cfg(unix)]
pub fn take_what_is_there(
    end: &rustix::fd::OwnedFd,
    into: &mut Vec<u8>,
) -> Result<bool, rustix::io::Errno> {
    use rustix::io::Errno;

    let mut chunk = [0_u8; 4096];
    let first = into.len();
    while into.len() - first < READ_SLICE {
        match rustix::io::read(end, &mut chunk) {
            Ok(0) | Err(Errno::IO) => return Ok(true),
            Ok(count) => into.extend_from_slice(&chunk[..count]),
            Err(Errno::INTR) => {}
            Err(Errno::AGAIN) => return Ok(false),
            Err(other) => return Err(other),
        }
    }
    // A slice was taken and the end has not been reached: the caller reads its limits and comes back.
    Ok(false)
}

/// Whether the program `leader` started has ended, which it sees without reaping it: a reaped
/// child's id can be given to another process, and the caller signals the group of this id only
/// while the id is still the child's.
///
/// # Errors
///
/// Fails when the wait itself fails, which is what a program that something else reaped gives.
#[cfg(unix)]
fn has_ended_unreaped(leader: rustix::process::Pid) -> Result<bool, rustix::io::Errno> {
    use rustix::process::{WaitId, WaitIdOptions, waitid};

    Ok(matches!(
        waitid(
            WaitId::Pid(leader),
            WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG,
        )?,
        Some(status) if status.exited() || status.killed() || status.dumped()
    ))
}

/// The cut of what a run wrote, as text, kept to two thousand characters.
#[cfg(unix)]
fn cut(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).chars().take(2000).collect()
}

/// How long a run on a terminal may take.
#[cfg(unix)]
#[derive(Clone, Copy)]
pub struct TerminalLimits {
    /// How long the program may run.
    pub run: std::time::Duration,
    /// How long its terminal and its standard error may stay open after it has ended.
    pub hand_back: std::time::Duration,
}

#[cfg(unix)]
impl TerminalLimits {
    /// The limits of every run that is not testing the helper itself.
    pub const STANDARD: Self = Self {
        run: std::time::Duration::from_secs(60),
        hand_back: std::time::Duration::from_secs(10),
    };
}

/// Ends a run that reached a limit, and says what became of it. This is the one place in the helper
/// that signals, and its caller panics with the account it returns.
///
/// The group of the program `leader` is signalled once (KILL), and only while the program is still
/// unreaped, so that its id is still its own: the program is reaped last, after the ends are closed,
/// and the account says whether the signal could be sent. A leader
/// that is no longer there to be waited on makes this panic with no signal sent, since the id may
/// then be another process's. `what` says which program reached which limit.
///
/// # Panics
///
/// Panics, with no signal sent, when the program is not waitable.
#[cfg(unix)]
fn end_the_run(
    mut child: std::process::Child,
    leader: rustix::process::Pid,
    master: rustix::fd::OwnedFd,
    stderr: rustix::fd::OwnedFd,
    what: &str,
) -> String {
    use rustix::process::{Signal, kill_process_group};
    use std::time::{Duration, Instant};

    if let Err(error) = has_ended_unreaped(leader) {
        panic!(
            "{what}; no signal went to its group, because its leader is not there to be waited \
             on: {error}"
        );
    }
    let signalled = match kill_process_group(leader, Signal::KILL) {
        Ok(()) => "its group was signalled".to_owned(),
        Err(error) => format!("its group could not be signalled ({error})"),
    };
    drop(master);
    drop(stderr);
    let patience = Instant::now() + Duration::from_secs(10);
    let reaped = loop {
        match child.try_wait() {
            Ok(Some(_)) => break "was reaped",
            Ok(None) if Instant::now() < patience => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) | Err(_) => break "could not be reaped within ten seconds",
        }
    };
    format!("{signalled}; its terminal and standard error were closed; it {reaped}")
}

/// Runs a program with a pseudo-terminal as its standard output and nothing on its standard input,
/// in exactly the environment it is given, and waits for it.
///
/// Git starts a pager only when its standard output is a terminal. A test that gives it a pipe
/// cannot tell a pager that was disabled from one that never had the chance to start, so the
/// pager cases run Git here.
///
/// The run is one loop of the calling thread, with no thread of its own: it reads the terminal and
/// the program's standard error as each has something to give, and sees the program's end without
/// reaping it. It is done when the program has ended and both have reached their own end. The
/// program leads a process group of its own, and each of two limits is a failure: the program has
/// not ended within the run limit (a minute), or it has ended and its terminal or standard error is
/// still open, because something it started holds it, after the hand-back limit (ten seconds). A
/// limit that is reached signals the program's group once (see `end_the_run`), closes the terminal,
/// reaps the program and panics, even when all of that went well, so a run that returns has
/// signalled nothing. Each end is read a slice at a time (see [`READ_SLICE`]), so that a program
/// that writes without end does not keep the loop from reading its limits.
///
/// # Panics
///
/// Panics when the terminal cannot be made, when the program cannot be started, when a limit is
/// reached, and when the terminal, the standard error or the program cannot be read or waited on.
/// The panic names the program, the limit and what was read, cut to two thousand characters.
#[cfg(unix)]
#[must_use]
pub fn run_on_a_terminal(
    program: &Path,
    directory: &Path,
    arguments: &[std::ffi::OsString],
    environment: &[(std::ffi::OsString, std::ffi::OsString)],
) -> TerminalRun {
    run_on_a_terminal_within(
        open_terminal_master(),
        TerminalLimits::STANDARD,
        program,
        directory,
        arguments,
        environment,
    )
}

/// Runs a program as [`run_on_a_terminal`] does, on the terminal whose master end it is given and
/// within the limits it is given.
///
/// # Panics
///
/// Panics as [`run_on_a_terminal`] does.
#[cfg(unix)]
#[must_use]
pub fn run_on_a_terminal_within(
    master: rustix::fd::OwnedFd,
    limits: TerminalLimits,
    program: &Path,
    directory: &Path,
    arguments: &[std::ffi::OsString],
    environment: &[(std::ffi::OsString, std::ffi::OsString)],
) -> TerminalRun {
    use std::os::unix::ffi::OsStringExt as _;
    use std::os::unix::process::CommandExt as _;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    use rustix::fs::{Mode, OFlags};
    use rustix::process::Pid;
    use rustix::pty::ptsname;

    let name = PathBuf::from(std::ffi::OsString::from_vec(
        ptsname(&master, Vec::new())
            .expect("the terminal has a name")
            .into_bytes(),
    ));
    let slave = rustix::fs::open(
        &name,
        OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .expect("the terminal's other end opens");
    make_nonblocking(&master);
    let mut child = {
        // The command holds the terminal's other end until it is dropped, and the terminal reports
        // its end only once nobody holds that end open, so the command goes at the end of this block.
        let mut command = Command::new(program);
        command
            .current_dir(directory)
            .args(arguments)
            .env_clear()
            // The program leads a group of its own, so that whatever it starts can be ended with it.
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::from(slave))
            .stderr(Stdio::piped());
        for (name, value) in environment {
            command.env(name, value);
        }
        command.spawn().expect("the program starts")
    };
    // The one group this function may signal: the one the program leads, whose id is the program's
    // own. The id is the program's only while the program is unreaped, and `end_the_run` signals
    // only then. A group id of 0 or 1 would reach this process's own group or every process the
    // caller may signal, so such an id signals nothing at all.
    let Some(leader) = i32::try_from(child.id())
        .ok()
        .filter(|raw| *raw > 1)
        .and_then(Pid::from_raw)
        .filter(|leader| *leader != Pid::INIT)
    else {
        let _ = child.kill();
        let _ = child.wait();
        panic!(
            "{} has no process group of its own that can be ended",
            program.display()
        );
    };
    let stderr = rustix::fd::OwnedFd::from(child.stderr.take().expect("standard error is a pipe"));
    make_nonblocking(&stderr);

    let (mut terminal, mut complaint) = (Vec::new(), Vec::new());
    let (mut terminal_open, mut stderr_open) = (true, true);
    let started = Instant::now();
    let mut ended_at: Option<Instant> = None;
    loop {
        let before = terminal.len() + complaint.len();
        let mut trouble = None;
        for (end, open, bytes, which) in [
            (&master, &mut terminal_open, &mut terminal, "terminal"),
            (&stderr, &mut stderr_open, &mut complaint, "standard error"),
        ] {
            if *open {
                match take_what_is_there(end, bytes) {
                    Ok(reached) => *open = !reached,
                    Err(error) => trouble = Some(format!("could not read its {which}: {error}")),
                }
            }
        }
        if ended_at.is_none() {
            match has_ended_unreaped(leader) {
                Ok(true) => ended_at = Some(Instant::now()),
                Ok(false) => {}
                Err(error) => trouble = Some(format!("could not be waited on: {error}")),
            }
        }
        if ended_at.is_some() && !terminal_open && !stderr_open {
            break;
        }
        let late = match ended_at {
            None if started.elapsed() > limits.run => {
                Some(format!("did not end within {:?}", limits.run))
            }
            Some(at) if at.elapsed() > limits.hand_back => Some(format!(
                "ended, but {} still open {:?} later",
                match (terminal_open, stderr_open) {
                    (true, true) => "its terminal and standard error are",
                    (true, false) => "its terminal is",
                    _ => "its standard error is",
                },
                limits.hand_back
            )),
            _ => None,
        };
        if let Some(reason) = trouble.or(late) {
            let ended = end_the_run(
                child,
                leader,
                master,
                stderr,
                &format!("{} {reason}", program.display()),
            );
            panic!(
                "{} {reason}: {ended}. It wrote {:?} to the terminal and {:?} to its standard \
                 error.",
                program.display(),
                cut(&terminal),
                cut(&complaint)
            );
        }
        if terminal.len() + complaint.len() == before {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    // Both ends have reached their own end and the program has ended: nothing was signalled, and
    // the program is reaped here, with the id still its own.
    let status = child.wait().expect("the program ended and is reaped");
    TerminalRun {
        status: status.code(),
        terminal: String::from_utf8_lossy(&terminal).into_owned(),
        stderr: String::from_utf8_lossy(&complaint).into_owned(),
    }
}

/// Runs installed Git on a terminal of its own, as [`plain_git`] runs it on a pipe.
///
/// # Panics
///
/// Panics as [`run_on_a_terminal`] does.
#[cfg(unix)]
#[must_use]
pub fn plain_git_on_a_terminal(
    directory: &Path,
    arguments: &[&str],
    environment: &[(&str, &OsStr)],
) -> TerminalRun {
    let mut variables: Vec<(std::ffi::OsString, std::ffi::OsString)> = vec![
        ("PATH".into(), std::env::var_os("PATH").unwrap_or_default()),
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
        ("GIT_CONFIG_SYSTEM".into(), "/dev/null".into()),
        ("LC_ALL".into(), "C".into()),
    ];
    variables.extend(
        environment
            .iter()
            .map(|(name, value)| ((*name).into(), (*value).to_owned())),
    );
    let arguments: Vec<std::ffi::OsString> = arguments.iter().map(Into::into).collect();
    run_on_a_terminal(Path::new("git"), directory, &arguments, &variables)
}

/// How a run that a case expects to panic ended.
pub enum HowItEnded {
    /// It returned.
    Returned,
    /// It panicked, with these words.
    Panicked(String),
    /// It was still going when the case's patience ran out.
    NotOver,
}

/// Runs `run` on a thread of its own and says how it ended, waiting at most `patience` for that.
///
/// A case that expects a panic asks for it here instead of catching it in its own body, so that
/// what the case asserts about it stays in the case, and a run that never ends fails the case at
/// its patience and not at the harness's. A run that is still going then stays on its thread until
/// this process ends.
///
/// # Panics
///
/// Panics when the thread cannot be started.
#[must_use]
pub fn how_it_ended<R>(
    patience: std::time::Duration,
    run: impl FnOnce() -> R + Send + 'static,
) -> HowItEnded {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("a run a case expects to panic".to_owned())
        .spawn(move || {
            let ended = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
                Ok(_) => HowItEnded::Returned,
                Err(payload) => HowItEnded::Panicked(
                    payload
                        .downcast_ref::<String>()
                        .cloned()
                        .or_else(|| {
                            payload
                                .downcast_ref::<&str>()
                                .map(|words| (*words).to_owned())
                        })
                        .unwrap_or_else(|| "a panic that carried no words".to_owned()),
                ),
            };
            let _ = sender.send(ended);
        })
        .expect("the thread starts");
    receiver
        .recv_timeout(patience)
        .unwrap_or(HowItEnded::NotOver)
}

/// Makes a FIFO at `path` and opens it for reading without waiting for a writer.
///
/// The reader of a FIFO reads its end once no process holds the write end open, a program that has
/// been ended but not yet reaped included, since a program holds nothing once it has ended. A case
/// uses that to see that every program that inherited the write end is gone.
///
/// # Panics
///
/// Panics when the FIFO cannot be made or opened.
#[cfg(unix)]
#[must_use]
pub fn fifo_for_reading(path: &Path) -> rustix::fd::OwnedFd {
    use rustix::fs::{Mode, OFlags};

    let made = Command::new("mkfifo")
        .arg(path)
        .status()
        .expect("mkfifo runs");
    assert!(made.success(), "a FIFO is made at {}", path.display());
    rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .expect("the FIFO opens for reading")
}

/// Whether no process holds the write end of `reader` open any more, waiting up to `patience` for
/// the last one to let go.
///
/// # Panics
///
/// Panics when the FIFO cannot be read for a reason other than having nothing to read yet.
#[cfg(unix)]
#[must_use]
pub fn fifo_has_no_writer(reader: &rustix::fd::OwnedFd, patience: std::time::Duration) -> bool {
    use rustix::io::Errno;

    let until = std::time::Instant::now() + patience;
    let mut chunk = [0_u8; 64];
    while std::time::Instant::now() < until {
        match rustix::io::read(reader, &mut chunk) {
            Ok(0) => return true,
            Ok(_) | Err(Errno::INTR) => {}
            Err(Errno::AGAIN) => std::thread::sleep(std::time::Duration::from_millis(20)),
            Err(other) => panic!("the FIFO could not be read: {other}"),
        }
    }
    false
}

/// Opens the other end of the terminal whose master end is `master`, without waiting for anything
/// and without making it anyone's controlling terminal.
///
/// A case that holds this end sees what became of the master: a read of it finds nothing to read
/// for as long as some process holds the master open, and finds the terminal's end once nobody does.
///
/// # Panics
///
/// Panics when the terminal has no name or its other end does not open.
#[cfg(unix)]
#[must_use]
pub fn open_slave_end(master: &rustix::fd::OwnedFd) -> rustix::fd::OwnedFd {
    use std::os::unix::ffi::OsStringExt as _;

    use rustix::fs::{Mode, OFlags};

    let name = PathBuf::from(std::ffi::OsString::from_vec(
        rustix::pty::ptsname(master, Vec::new())
            .expect("the terminal has a name")
            .into_bytes(),
    ));
    rustix::fs::open(
        &name,
        OFlags::RDWR | OFlags::NOCTTY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .expect("the terminal's other end opens")
}

/// Whether nobody holds the master end open at this moment, as the held other end `slave` shows.
///
/// This shows the end state only: it cannot tell which close made the master go, the helper's own
/// or the unwinding of a panic that dropped it.
///
/// # Panics
///
/// Panics when the terminal has bytes for the slave end, which nobody here writes.
#[cfg(unix)]
#[must_use]
pub fn master_is_closed(slave: &rustix::fd::OwnedFd) -> bool {
    use rustix::io::Errno;

    let mut chunk = [0_u8; 64];
    loop {
        match rustix::io::read(slave, &mut chunk) {
            // Nothing to read, and the end is not there: the master end is held open by someone.
            Err(Errno::AGAIN) => return false,
            Err(Errno::INTR) => {}
            // Linux reports the end of a terminal whose master is closed as an error, and macOS as
            // a read of nothing.
            Ok(0) | Err(_) => return true,
            Ok(count) => panic!("the terminal has {count} bytes that nobody wrote"),
        }
    }
}

/// Whether the master end is closed, as [`master_is_closed`] shows it, waiting up to `patience`
/// for the last holder of it to let go. It shows the end state only, as that function does.
///
/// # Panics
///
/// Panics as [`master_is_closed`] does.
#[cfg(unix)]
#[must_use]
pub fn master_is_closed_within(slave: &rustix::fd::OwnedFd, patience: std::time::Duration) -> bool {
    let until = std::time::Instant::now() + patience;
    while !master_is_closed(slave) {
        if std::time::Instant::now() >= until {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    true
}

/// What the restricted profile hands to Git for one request: the program, the argument vector and
/// the environment, which are the profile's own settings without the boundary the service runs
/// them inside.
pub struct ProfileCommand {
    program: PathBuf,
    arguments: Vec<std::ffi::OsString>,
    environment: Vec<(std::ffi::OsString, std::ffi::OsString)>,
}

/// Asks the profile for the program, the arguments and the environment it would run one request
/// with. `temporary` is the invocation's own temporary directory, which the caller has made.
///
/// # Panics
///
/// Panics when installed Git is not found or the profile cannot build its environment.
#[must_use]
pub fn profile_command(
    profile: &kr_project::git::RestrictedProfile,
    request: &kr_project::git::GitRequest<'_>,
    temporary: &Path,
) -> ProfileCommand {
    ProfileCommand {
        program: profile
            .git()
            .expect("installed Git is found")
            .executable()
            .to_owned(),
        arguments: profile.argument_vector(request),
        environment: profile
            .environment(request, temporary)
            .expect("the profile's environment is built"),
    }
}

impl ProfileCommand {
    /// Runs it in `directory`, with the environment it was given and nothing else, standard output
    /// and standard error on pipes and nothing on standard input, and waits for it.
    ///
    /// # Panics
    ///
    /// Panics when the program cannot be started.
    #[must_use]
    pub fn output(&self, directory: &Path) -> std::process::Output {
        let mut command = Command::new(&self.program);
        command
            .current_dir(directory)
            .args(&self.arguments)
            .env_clear()
            .stdin(std::process::Stdio::null());
        for (name, value) in &self.environment {
            command.env(name, value);
        }
        command.output().expect("the program runs")
    }

    /// Runs it in `directory` as [`run_on_a_terminal`] does.
    ///
    /// # Panics
    ///
    /// Panics as [`run_on_a_terminal`] does.
    #[cfg(unix)]
    #[must_use]
    pub fn on_a_terminal(&self, directory: &Path) -> TerminalRun {
        run_on_a_terminal(&self.program, directory, &self.arguments, &self.environment)
    }
}

/// Replaces a directory by a copy of it, which is another object with the same contents.
///
/// # Panics
///
/// Panics when the directory cannot be moved or copied.
#[cfg(unix)]
pub fn replace_by_a_copy(directory: &std::path::Path) {
    let original = directory.with_extension("original");
    std::fs::rename(directory, &original).expect("the directory is moved aside");
    let copied = std::process::Command::new("cp")
        .arg("-R")
        .arg(&original)
        .arg(directory)
        .status()
        .expect("cp runs");
    assert!(copied.success(), "the directory is copied into its place");
}

/// Builds an ordinary repository with one commit.
///
/// # Panics
///
/// Panics when the repository cannot be built.
pub fn ordinary_repository(parent: &Path, name: &str) -> PathBuf {
    let path = parent.join(name);
    std::fs::create_dir_all(&path).expect("a directory for the repository");
    git_raw(&path, ["init", "--initial-branch=main"]);
    write(&path, "README.md", "a repository\n");
    write(&path, "src/lib.rs", "pub fn answer() -> u32 { 42 }\n");
    git_raw(&path, ["add", "-A"]);
    git_raw(&path, ["commit", "-m", "the first commit"]);
    path
}

/// What a filesystem does with two names that differ only by letter case.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaseRule {
    /// The two names are two entries, so two distinct trees may hold them.
    Sensitive,
    /// The two names are one entry, so the second resolves to whatever the first names.
    Insensitive,
}

impl CaseRule {
    /// Says which clause of the case-alias requirement a leg on this volume runs.
    #[must_use]
    pub const fn clause(self) -> &'static str {
        match self {
            Self::Sensitive => {
                "case-sensitive volume: two trees, a grant to one is refused for the other"
            }
            Self::Insensitive => "case-insensitive volume: the alias resolves to the granted tree",
        }
    }
}

/// Reads what the volume under `directory` does with names that differ only by letter case, and
/// names the clause the leg then runs.
///
/// `KR_TEST_VOLUME_CASE` is how a run names the kind of volume it means to be on (`sensitive` or
/// `insensitive`): a volume of the other kind fails the leg rather than letting it run the clause
/// it was not sent to show. Left unset, the leg runs the clause the volume allows.
///
/// # Panics
///
/// Panics when the volume cannot be probed, and when the run named the other kind of volume.
#[must_use]
pub fn case_rule_of(directory: &Path) -> CaseRule {
    let probe = directory.join("KrCaseProbe");
    std::fs::create_dir(&probe).expect("a probe directory");
    let rule = match std::fs::symlink_metadata(directory.join("krcaseprobe")) {
        Ok(_) => CaseRule::Insensitive,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => CaseRule::Sensitive,
        Err(error) => panic!("the volume could not be probed: {error}"),
    };
    std::fs::remove_dir(&probe).expect("the probe directory goes");
    let named = match std::env::var("KR_TEST_VOLUME_CASE").as_deref() {
        Ok("sensitive") => Some(CaseRule::Sensitive),
        Ok("insensitive") => Some(CaseRule::Insensitive),
        Ok(other) => panic!("KR_TEST_VOLUME_CASE is sensitive or insensitive, not {other:?}"),
        Err(_) => None,
    };
    if let Some(named) = named {
        assert_eq!(
            rule,
            named,
            "this run named a {named:?} volume and {} is on a {rule:?} one",
            directory.display()
        );
    }
    eprintln!("case-alias leg: {}", rule.clause());
    rule
}

/// Creates a named pipe nothing ever writes to, and returns its path.
///
/// Opening one for reading blocks until a writer arrives, so a child pointed at one cannot finish
/// on its own. That is what a test of the host's deadline needs: a child whose only way out is the
/// host ending it, rather than a real command racing a bound it might beat on a fast machine.
///
/// # Panics
///
/// Panics when the pipe cannot be created, and when what was created is not one.
#[cfg(unix)]
#[must_use]
pub fn pipe_nothing_writes_to(parent: &Path, name: &str) -> PathBuf {
    use std::os::unix::fs::FileTypeExt;

    let path = parent.join(name);
    let made = Command::new("mkfifo")
        .arg(&path)
        .status()
        .expect("mkfifo runs on this host");
    assert!(made.success(), "a named pipe at {}", path.display());
    let kind = std::fs::symlink_metadata(&path)
        .expect("the pipe this test just made")
        .file_type();
    assert!(
        kind.is_fifo(),
        "{} is a named pipe rather than {kind:?}",
        path.display()
    );
    path
}

/// Writes one file, creating the directories above it.
///
/// # Panics
///
/// Panics when the file cannot be written.
pub fn write(root: &Path, relative: &str, contents: &str) {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("the directories above the file");
    }
    std::fs::write(&path, contents).expect("the file is written");
}

/// Writes one file of bytes, creating the directories above it.
///
/// # Panics
///
/// Panics when the file cannot be written.
pub fn write_bytes(root: &Path, relative: &str, contents: &[u8]) {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("the directories above the file");
    }
    std::fs::write(&path, contents).expect("the file is written");
}

/// A repository with every execution-capable thing the fixture names planted in it.
pub struct Planted {
    /// Where the repository is.
    pub path: PathBuf,
    /// Where a helper that ran would write.
    pub sentinels: PathBuf,
    /// The marker program every planted entry invokes, which a test can plant further entries with.
    pub marker: PathBuf,
    /// The configuration keys that were planted and must be neutralised.
    pub neutralised: Vec<String>,
}

impl Planted {
    /// Returns the names of every sentinel that exists, which must be none.
    ///
    /// # Panics
    ///
    /// Panics when the sentinel directory cannot be read for a reason other than its absence.
    #[must_use]
    pub fn escaped(&self) -> Vec<String> {
        // The directory itself is required, not merely its emptiness: the fixture leaves it there
        // because a marker cannot create it, and a directory that has gone is a fixture whose
        // evidence has gone with it.
        names_in(&self.sentinels)
    }
}

/// Builds a repository with every neutralised entry of the fixture planted in it.
///
/// The marker program is copied in with its sentinel directory substituted, each configuration key
/// is set to invoke it with the name of its entry, every hook the fixture lists is written twice
/// (in the repository's own hook directory and in the one its `core.hooksPath` names), and the
/// attributes that name the drivers are committed.
///
/// # Panics
///
/// Panics when the repository cannot be built.
pub fn planted_repository(parent: &Path, name: &str, include_refused: bool) -> Planted {
    let fixture = restricted_profile_fixture();
    let path = ordinary_repository(parent, name);
    let sentinels = parent.join(format!("{name}-sentinels"));
    let marker = plant_marker(parent, name, &sentinels);
    // The attributes that name the drivers are committed *before* the configuration is planted,
    // because the fixture builder runs ordinary Git: a filter or a hook the builder triggered
    // would be a sentinel the service never asked for.
    let attributes: Vec<&str> = fixture["attributes"]
        .as_array()
        .expect("the fixture lists attributes")
        .iter()
        .map(|line| line.as_str().expect("each attribute is a line"))
        .collect();
    write(
        &path,
        ".gitattributes",
        &format!("{}\n", attributes.join("\n")),
    );
    git_raw(&path, ["add", "-A"]);
    git_raw(
        &path,
        ["commit", "-m", "the attributes that name the drivers"],
    );
    let mut neutralised = Vec::new();
    for entry in fixture["neutralised"]
        .as_array()
        .expect("the fixture lists its neutralised entries")
    {
        let key = entry["key"].as_str().expect("each entry names its key");
        let sentinel = entry["sentinel"]
            .as_str()
            .expect("each entry names its sentinel");
        neutralised.push(key.to_owned());
        let value = match key {
            // A hook directory and a template directory are directories rather than programs, so
            // they are planted as directories whose hooks are the marker.
            "core.hooksPath" => {
                let hooks = plant_hooks(parent, &format!("{name}-hooks-path"), &marker, &fixture);
                hooks.display().to_string()
            }
            "init.templateDir" => {
                let template = parent.join(format!("{name}-template"));
                let hooks = template.join("hooks");
                std::fs::create_dir_all(&hooks).expect("a template hook directory");
                for hook in fixture["hooks"]
                    .as_array()
                    .expect("the fixture lists hooks")
                {
                    let hook = hook.as_str().expect("each hook is a name");
                    copy_marker(&marker, &hooks.join(hook), &format!("template-hook-{hook}"));
                }
                template.display().to_string()
            }
            _ => format!("{} {sentinel}", marker.display()),
        };
        git_raw(&path, ["config", "--local", "--", key, &value]);
    }
    if include_refused {
        for entry in fixture["refused"]
            .as_array()
            .expect("the fixture lists its refused entries")
        {
            let key = entry["key"].as_str().expect("each entry names its key");
            let value = entry["value"].as_str().expect("each entry names its value");
            git_raw(&path, ["config", "--local", "--", key, value]);
        }
    }
    // The repository's own hook directory, which `core.hooksPath` above already replaces; both are
    // planted so the test proves neither is reached.
    let own_hooks = path.join(".git/hooks");
    std::fs::create_dir_all(&own_hooks).expect("the repository's own hook directory");
    for hook in fixture["hooks"]
        .as_array()
        .expect("the fixture lists hooks")
    {
        let hook = hook.as_str().expect("each hook is a name");
        copy_marker(&marker, &own_hooks.join(hook), &format!("own-hook-{hook}"));
    }
    // Nothing the fixture builder did counts: the sentinel directory starts empty at the moment
    // the service is first asked to do anything, and it stays there, because a marker that has to
    // create it cannot.
    empty_the_sentinels(&sentinels);
    Planted {
        path,
        sentinels,
        marker,
        neutralised,
    }
}

/// A parent repository holding a submodule whose own configuration plants a filter.
///
/// The submodule's configuration lives in the parent's modules directory, which the parent's own
/// configuration listing does not read: a driver defined there is one the audit cannot see. So the
/// host must never enter a submodule, and this is the fixture that proves it does not.
pub struct PlantedSubmodule {
    /// The parent repository.
    pub parent: PathBuf,
    /// The submodule's path inside it.
    pub submodule_path: String,
    /// Where the submodule's filter would write if it ran.
    pub sentinels: PathBuf,
}

impl PlantedSubmodule {
    /// Returns the names of every sentinel that exists, which must be none.
    ///
    /// # Panics
    ///
    /// Panics when the sentinel directory cannot be read for a reason other than its absence.
    #[must_use]
    pub fn escaped(&self) -> Vec<String> {
        // The directory itself is required, not merely its emptiness: the fixture leaves it there
        // because a marker cannot create it, and a directory that has gone is a fixture whose
        // evidence has gone with it.
        names_in(&self.sentinels)
    }
}

/// Builds a parent repository with a submodule whose own configuration plants a filter.
///
/// The submodule sits at `submodule_path` inside the parent, so a test can choose a path of its
/// own and look for it in what the host says afterwards.
///
/// # Panics
///
/// Panics when the repositories cannot be built.
pub fn planted_submodule(
    parent_directory: &Path,
    name: &str,
    submodule_path: &str,
) -> PlantedSubmodule {
    let sentinels = parent_directory.join(format!("{name}-submodule-sentinels"));
    let marker = plant_marker(parent_directory, &format!("{name}-submodule"), &sentinels);
    // The child, with an attribute that names a filter.
    let child = parent_directory.join(format!("{name}-child"));
    std::fs::create_dir_all(&child).expect("a directory for the child");
    git_raw(&child, ["init", "--initial-branch=main"]);
    write(
        &child, "a.txt", "a
",
    );
    write(
        &child,
        ".gitattributes",
        "* filter=child
",
    );
    git_raw(&child, ["add", "-A"]);
    git_raw(&child, ["commit", "-m", "the child"]);
    // The parent, with the child added as a submodule.
    let parent = ordinary_repository(parent_directory, name);
    git_raw(
        &parent,
        [
            OsStr::new("submodule"),
            OsStr::new("add"),
            OsStr::new("--quiet"),
            child.as_os_str(),
            OsStr::new(submodule_path),
        ],
    );
    git_raw(&parent, ["commit", "-m", "the submodule"]);
    // The filter is configured where the submodule's own repository is, which is inside the
    // parent's modules directory rather than anywhere the parent's configuration names.
    let inside = parent.join(submodule_path);
    git_raw(
        &inside,
        [
            OsStr::new("config"),
            OsStr::new("--local"),
            OsStr::new("--"),
            OsStr::new("filter.child.clean"),
            marker.as_os_str(),
        ],
    );
    git_raw(
        &inside,
        [
            OsStr::new("config"),
            OsStr::new("--local"),
            OsStr::new("--"),
            OsStr::new("filter.child.smudge"),
            marker.as_os_str(),
        ],
    );
    // Something inside the submodule for the filter to be invoked on.
    write(
        &inside,
        "a.txt",
        "changed inside the submodule
",
    );
    empty_the_sentinels(&sentinels);
    PlantedSubmodule {
        parent,
        submodule_path: submodule_path.to_owned(),
        sentinels,
    }
}

/// Plants one execution-capable configuration key on a repository, with a name of this host's
/// choosing rather than one the audit's own spelling would match.
///
/// # Panics
///
/// Panics when the configuration cannot be written.
pub fn plant_named_driver(parent: &Path, repository: &Path, name: &str, key: &str) -> PathBuf {
    let sentinels = parent.join(format!("{name}-sentinels"));
    let marker = plant_marker(parent, name, &sentinels);
    for leaf in ["clean", "smudge"] {
        git_raw(
            repository,
            [
                OsStr::new("config"),
                OsStr::new("--local"),
                OsStr::new("--"),
                OsStr::new(&format!("filter.{key}.{leaf}")),
                marker.as_os_str(),
            ],
        );
    }
    write(
        repository,
        ".gitattributes",
        &format!(
            "* filter={key}
"
        ),
    );
    git_raw(repository, ["add", "-A"]);
    git_raw(repository, ["commit", "-m", "the attribute"]);
    write(
        repository,
        "a.txt",
        "changed after the commit
",
    );
    empty_the_sentinels(&sentinels);
    sentinels
}

/// Copies the marker program out of the fixture with its sentinel directory substituted.
/// Empties the sentinel directory without taking it away.
///
/// The marker records with a shell redirection, which needs no program, but it can only create the
/// directory with `mkdir`, and the restricted profile's `PATH` is `/usr/bin` and Git's own helper
/// directory: on this platform `mkdir` is in `/bin` and is not found there. A fixture that removed
/// the directory would therefore leave a marker that cannot record, and every "no sentinel
/// appeared" assertion would pass whether a helper ran or not. So the directory stays and only what
/// is in it goes.
///
/// # Panics
///
/// Panics when the directory cannot be emptied or read.
pub fn empty_the_sentinels(sentinels: &Path) {
    std::fs::create_dir_all(sentinels).expect("the sentinel directory");
    for name in names_in(sentinels) {
        let path = sentinels.join(&name);
        let found = std::fs::symlink_metadata(&path).expect("what the sentinel directory holds");
        if found.is_dir() {
            std::fs::remove_dir_all(&path).expect("a directory inside the sentinel directory goes");
        } else {
            std::fs::remove_file(&path).expect("a sentinel goes");
        }
    }
    assert_eq!(
        names_in(sentinels),
        Vec::<String>::new(),
        "the sentinel directory starts empty and stays where a marker can write into it"
    );
}

/// Plants the marker program and proves it can record a run into the sentinel directory it is
/// given.
///
/// # Panics
///
/// Panics when the program cannot be written, run, or does not record its own run.
pub fn plant_marker(parent: &Path, name: &str, sentinels: &Path) -> PathBuf {
    let fixture = restricted_profile_fixture();
    let source = fixture["marker_program"][if cfg!(windows) { "windows" } else { "unix" }]
        .as_str()
        .expect("the fixture names its marker program");
    let body = std::fs::read_to_string(fixture_path().join(source))
        .expect("the marker program is readable");
    let body = body.replace("@SENTINELS@", &sentinels.display().to_string());
    let marker = parent.join(format!(
        "{name}-marker{}",
        if cfg!(windows) { ".cmd" } else { ".sh" }
    ));
    kr_ipc::testing::place_script(&marker, &body);
    prove_the_marker_records(&marker, sentinels);
    marker
}

/// Runs the planted marker once and requires it to leave its evidence.
///
/// Every restricted-profile assertion is "no sentinel appeared", and that is only evidence when a
/// helper which ran *would* have left one. The marker records what it can and exits zero, because a
/// helper that failed the command would hide itself behind an ordinary error; the cost of that is
/// that a marker which could not write looks exactly like a marker that never ran. So the recorder
/// is proved here, in the environment the test will run it in, before any of those assertions means
/// anything: the program is invoked with a name of this helper's own, the file it should have
/// written is required, and it is taken away again so the test starts with nothing.
///
/// # Panics
///
/// Panics when the marker does not record its own run.
fn prove_the_marker_records(marker: &Path, sentinels: &Path) {
    const CONTROL: &str = "the-recorder-itself";

    std::fs::create_dir_all(sentinels).expect("the sentinel directory");
    // With nothing in its environment, which is at least as bare as the one the restricted profile
    // gives a Git child: a marker that records under this records under that. It was placed by
    // `kr_ipc::testing::place_script`, so nothing holds it open for writing and it starts the first
    // time.
    let status = Command::new(marker)
        .arg(CONTROL)
        .env_clear()
        .stdin(std::process::Stdio::null())
        .status()
        .unwrap_or_else(|error| panic!("the planted marker runs: {error:?}"));
    assert!(status.success(), "the planted marker exits zero: {status}");
    let recorded = sentinels.join(CONTROL);
    assert!(
        std::fs::symlink_metadata(&recorded).is_ok(),
        "the planted marker records its own run at {}, so that finding no sentinel later is \
         evidence that nothing ran rather than evidence that nothing could be written",
        recorded.display()
    );
    std::fs::remove_file(&recorded).expect("the control the recorder left is taken away again");
}

fn plant_hooks(parent: &Path, name: &str, marker: &Path, fixture: &serde_json::Value) -> PathBuf {
    let hooks = parent.join(name);
    std::fs::create_dir_all(&hooks).expect("a hook directory");
    for hook in fixture["hooks"]
        .as_array()
        .expect("the fixture lists hooks")
    {
        let hook = hook.as_str().expect("each hook is a name");
        copy_marker(marker, &hooks.join(hook), &format!("hooks-path-{hook}"));
    }
    hooks
}

/// Writes one hook that invokes the marker with a name of its own.
fn copy_marker(marker: &Path, destination: &Path, sentinel: &str) {
    let body = if cfg!(windows) {
        format!("@echo off\r\ncall \"{}\" {sentinel}\r\n", marker.display())
    } else {
        format!("#!/bin/sh\nexec \"{}\" {sentinel}\n", marker.display())
    };
    kr_ipc::testing::place_script(destination, &body);
}

/// A destination request for one name inside a directory.
#[must_use]
pub fn destination(
    environment_id: kr_protocol::ids::EnvironmentId,
    parent: &Path,
    name: &str,
) -> kr_protocol::project::DestinationRequest {
    kr_protocol::project::DestinationRequest {
        environment_id,
        parent: kr_protocol::project::DestinationParent::Host {
            path: parent.display().to_string(),
        },
        name: name.to_owned(),
    }
}

/// The action one test submits its mutation under.
#[must_use]
pub fn action(method: &str, seed: u8) -> kr_project::store::Action {
    kr_project::store::Action {
        actor_id: kr_protocol::ids::ActorId::new("local:test").expect("a valid principal"),
        action_id: kr_protocol::scalars::Uuid::from_bytes([seed; 16]),
        method: method.to_owned(),
        payload_digest: kr_protocol::scalars::Digest256::from_bytes([seed; 32]),
    }
}

/// The principal every test acts as.
#[must_use]
pub fn actor() -> kr_protocol::ids::ActorId {
    kr_protocol::ids::ActorId::new("local:test").expect("a valid principal")
}

/// The policy that copies everything uncommitted into a new workspace.
#[must_use]
pub const fn include_everything() -> kr_protocol::project::InclusionPolicy {
    use kr_protocol::project::InclusionChoice::Include;

    kr_protocol::project::InclusionPolicy {
        dirty_files: Include,
        untracked_files: Include,
        submodules: Include,
        binary_files: Include,
        generated_artefacts: Include,
    }
}

/// The daemon's owner, as the location tests stand it in.
///
/// It issues challenges the way the daemon's ceremony does, keeps them outstanding in a ledger of
/// its own, verifies a proof only when it answers a challenge it issued for exactly the
/// enlargement the service presents and carries the signature [`sign`] makes, and spends each
/// challenge once. A test can make the ledger let every challenge go, as its deadline would, and
/// can make the ledger let a challenge go between its verification and its spending.
#[derive(Debug, Default)]
pub struct TestOwner {
    /// The paired devices this owner knows, by the grant each holds: what the daemon's own
    /// records say, which is where a challenge for a device's location takes its destination.
    devices: std::sync::Mutex<
        std::collections::BTreeMap<
            kr_protocol::ids::GrantId,
            kr_protocol::pairing::DevicePublicKeys,
        >,
    >,
    outstanding: std::sync::Mutex<
        Vec<(
            kr_protocol::pairing::OwnerConfirmationRequest,
            kr_project::policy::Enlargement,
        )>,
    >,
    issued: std::sync::atomic::AtomicU64,
    lapse_after_verifying: std::sync::atomic::AtomicBool,
    held_verification:
        std::sync::Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    held_spending:
        std::sync::Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
}

/// The signature a test owner's proof carries.
const TEST_SIGNATURE: [u8; 64] = [0x5a; 64];

impl TestOwner {
    /// Records that the device holding `grant` has declared `keys`, as the daemon's records say.
    pub fn knows_device(
        &self,
        grant: kr_protocol::ids::GrantId,
        keys: kr_protocol::pairing::DevicePublicKeys,
    ) {
        self.devices
            .lock()
            .expect("the devices")
            .insert(grant, keys);
    }

    /// Returns the keys of the device an enlargement names, as they stand now.
    fn destination(
        &self,
        enlargement: &kr_project::policy::Enlargement,
    ) -> Result<Option<kr_protocol::pairing::DevicePublicKeys>, kr_protocol::error::ProtocolError>
    {
        let Some(grant) = enlargement.destination else {
            return Ok(None);
        };
        self.devices
            .lock()
            .expect("the devices")
            .get(&grant)
            .copied()
            .map(Some)
            .ok_or_else(|| {
                kr_protocol::error::ProtocolError::new(
                    kr_protocol::error::ErrorCode::PermissionDenied,
                    format!("no paired device holds grant {grant}"),
                )
            })
    }

    /// Returns how many challenges this owner has issued.
    #[must_use]
    pub fn issued(&self) -> u64 {
        self.issued.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Returns how many challenges are still outstanding.
    #[must_use]
    pub fn outstanding(&self) -> usize {
        self.outstanding.lock().expect("the challenges").len()
    }

    /// Lets every outstanding challenge go, as the ledger's own deadline does.
    pub fn let_everything_go(&self) {
        self.outstanding.lock().expect("the challenges").clear();
    }

    /// Makes the next verified challenge lapse before it can be spent.
    pub fn lapse_after_verifying(&self) {
        self.lapse_after_verifying
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Holds the next verification until the test lets it go.
    ///
    /// Returns what says the verification has started and what lets it finish, so a test can act
    /// in the moment a proof is being verified.
    #[must_use]
    pub fn hold_next_verification(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (started, entered) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        *self.held_verification.lock().expect("the hold") = Some((started, released));
        (entered, release)
    }

    /// Holds the next spending of a challenge until the test lets it go.
    ///
    /// By then the action is claimed, which is the moment a repeat of it could arrive.
    #[must_use]
    pub fn hold_next_spending(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (started, entered) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        *self.held_spending.lock().expect("the hold") = Some((started, released));
        (entered, release)
    }

    fn refused(why: &str) -> kr_protocol::error::ProtocolError {
        kr_protocol::error::ProtocolError::new(
            kr_protocol::error::ErrorCode::OwnerConfirmationRequired,
            format!("the owner's confirmation does not authorise this: {why}"),
        )
    }
}

impl kr_project::policy::OwnerAuthority for TestOwner {
    fn challenge(
        &self,
        enlargement: &kr_project::policy::Enlargement,
    ) -> Result<kr_protocol::pairing::OwnerConfirmationRequest, kr_protocol::error::ProtocolError>
    {
        let number = self
            .issued
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            .wrapping_add(1);
        let mut identity = [0_u8; 16];
        identity[..8].copy_from_slice(&number.to_be_bytes());
        let request = kr_protocol::pairing::OwnerConfirmationRequest {
            confirmation_id: kr_protocol::ids::ConfirmationId::new(
                kr_protocol::scalars::Uuid::from_bytes(identity),
            ),
            action: kr_protocol::pairing::SensitiveAction::EnlargeGrant,
            action_digest: enlargement.action_digest,
            destination_keys: kr_protocol::scalars::Nullable(self.destination(enlargement)?),
            destination_rights: enlargement.rights.clone(),
            host_device_id: kr_protocol::ids::DeviceId::new(
                kr_protocol::scalars::Uuid::from_bytes([0x11; 16]),
            ),
            host_endpoint_id: kr_protocol::scalars::EndpointKey::from_bytes([0x22; 32]),
            nonce: kr_protocol::scalars::Nonce256::from_bytes([0x33; 32]),
            expires_at_ms: kr_protocol::scalars::TimestampMs::new(kr_ipc::now_ms().get() + 120_000),
        };
        self.outstanding
            .lock()
            .expect("the challenges")
            .push((request.clone(), enlargement.clone()));
        Ok(request)
    }

    fn outstanding(&self, request: &kr_protocol::pairing::OwnerConfirmationRequest) -> bool {
        self.outstanding
            .lock()
            .expect("the challenges")
            .iter()
            .any(|(issued, _)| issued == request)
    }

    fn verify(
        &self,
        enlargement: &kr_project::policy::Enlargement,
        proof: &kr_protocol::pairing::OwnerConfirmationProof,
    ) -> Result<(), kr_protocol::error::ProtocolError> {
        let held = self.held_verification.lock().expect("the hold").take();
        if let Some((started, released)) = held {
            started.send(()).expect("the test is waiting");
            released
                .recv()
                .expect("the test lets the verification finish");
        }
        if proof.signature != kr_protocol::scalars::Signature64::from_bytes(TEST_SIGNATURE) {
            return Err(Self::refused("the signature is not the owner's"));
        }
        let mut outstanding = self.outstanding.lock().expect("the challenges");
        let Some(position) = outstanding
            .iter()
            .position(|(request, _)| request == &proof.request)
        else {
            return Err(Self::refused("no such challenge is outstanding"));
        };
        if &outstanding[position].1 != enlargement
            || proof.request.action_digest != enlargement.action_digest
            || proof.request.destination_rights != enlargement.rights
            || proof.request.destination_keys.0 != self.destination(enlargement)?
        {
            return Err(Self::refused("the challenge was issued for something else"));
        }
        if self
            .lapse_after_verifying
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            outstanding.remove(position);
        }
        Ok(())
    }

    fn consume(
        &self,
        enlargement: &kr_project::policy::Enlargement,
        proof: &kr_protocol::pairing::OwnerConfirmationProof,
    ) -> Result<(), kr_protocol::error::ProtocolError> {
        let held = self.held_spending.lock().expect("the hold").take();
        if let Some((started, released)) = held {
            started.send(()).expect("the test is waiting");
            released.recv().expect("the test lets the spending finish");
        }
        let mut outstanding = self.outstanding.lock().expect("the challenges");
        let Some(position) = outstanding
            .iter()
            .position(|(request, _)| request == &proof.request)
        else {
            return Err(Self::refused(
                "the challenge has run out or was already spent",
            ));
        };
        if proof.request.destination_keys.0 != self.destination(enlargement)? {
            return Err(Self::refused(
                "the device the challenge names no longer holds those keys",
            ));
        }
        outstanding.remove(position);
        Ok(())
    }
}

/// The owner's proof for one challenge.
#[must_use]
pub fn sign(
    request: &kr_protocol::pairing::OwnerConfirmationRequest,
) -> kr_protocol::pairing::OwnerConfirmationProof {
    kr_protocol::pairing::OwnerConfirmationProof {
        request: request.clone(),
        channel: kr_protocol::pairing::ConfirmationChannel::EnrolledPresenceSigner,
        signer_key_id: kr_protocol::scalars::KeyId::from_bytes([0x44; 32]),
        signature: kr_protocol::scalars::Signature64::from_bytes(TEST_SIGNATURE),
        authenticator: None,
    }
}

/// One submission of an action. The same action identifier carries a different payload digest
/// once its proof is added, as a real submission's does.
#[must_use]
pub fn submission(method: &str, seed: u8, proven: bool) -> kr_project::store::Action {
    let mut digest = [seed; 32];
    if proven {
        digest[0] ^= 0x80;
    }
    kr_project::store::Action {
        actor_id: actor(),
        action_id: kr_protocol::scalars::Uuid::from_bytes([seed; 16]),
        method: method.to_owned(),
        payload_digest: kr_protocol::scalars::Digest256::from_bytes(digest),
    }
}

/// Authorises one directory as the owner's location for one purpose, end to end: the first
/// submission is answered with a challenge, and the same action carrying the owner's proof
/// authorises it.
///
/// # Panics
///
/// Panics when the directory cannot be made or either submission is not answered as expected.
pub fn authorise_location(
    service: &ProjectService,
    owner: &TestOwner,
    root: &Path,
    purpose: kr_protocol::project::LocationPurpose,
    seed: u8,
) -> kr_protocol::ids::ProjectLocationId {
    use kr_protocol::project::{LocationAuthorisation, ProjectLocationAuthoriseParams};
    use kr_protocol::scalars::Nullable;

    std::fs::create_dir_all(root).expect("a directory to authorise");
    let params = ProjectLocationAuthoriseParams {
        location_id: Nullable(None),
        environment_id: service.environment_id(),
        grant_id: Nullable(None),
        purpose,
        label: "a place the owner chose".to_owned(),
        path: root.display().to_string(),
        owner_confirmation: Nullable(None),
    };
    let first = service
        .project_location_authorise(
            &actor(),
            &params,
            Some(&submission("project.location.authorise", seed, false)),
            Some(owner),
        )
        .expect("the first submission is answered");
    let LocationAuthorisation::ConfirmationRequired { request } = first.outcome else {
        panic!("a first submission with no proof authorises nothing");
    };
    let proven = ProjectLocationAuthoriseParams {
        owner_confirmation: Nullable(Some(sign(&request))),
        ..params
    };
    match service
        .project_location_authorise(
            &actor(),
            &proven,
            Some(&submission("project.location.authorise", seed, true)),
            Some(owner),
        )
        .expect("the confirmed authorisation succeeds")
        .outcome
    {
        LocationAuthorisation::Authorised { location } => location.location_id,
        LocationAuthorisation::ConfirmationRequired { .. } => {
            panic!("a submission carrying a proof is not answered with another challenge")
        }
    }
}

/// Withdraws one location as the owner.
///
/// # Panics
///
/// Panics when the withdrawal is refused.
pub fn withdraw_location(
    service: &ProjectService,
    location: kr_protocol::ids::ProjectLocationId,
    seed: u8,
) {
    service
        .project_location_withdraw(
            &kr_protocol::project::ProjectLocationWithdrawParams {
                location_id: location,
            },
            Some(&action("project.location.withdraw", seed)),
        )
        .expect("the owner withdraws the location");
}

/// Returns the kinds of every event the outbox of one environment's journal holds, in order.
///
/// Read from the file rather than through the service, because what is being established is what
/// a consumer of the outbox would read.
#[must_use]
pub fn outbox(host: &TempHost) -> Vec<(String, String)> {
    let journal = ProjectService::root_of(&host.environment()).join("projects.sqlite");
    let connection = rusqlite::Connection::open(&journal).expect("the journal opens");
    let mut statement = connection
        .prepare("SELECT kind, subject FROM events ORDER BY sequence")
        .expect("the outbox reads");
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("the outbox reads")
        .map(|row| row.expect("an event"))
        .collect()
}

/// The two ways a journal fails to record a filesystem a check found, where it had none.
#[derive(Clone, Copy, Debug)]
pub enum Unrecorded {
    /// The write fails.
    Fails,
    /// The write finds nothing to replace, as it does when the record changed under it.
    FindsNothing,
}

impl Unrecorded {
    /// Both of them.
    pub const BOTH: [Self; 2] = [Self::Fails, Self::FindsNothing];

    /// Makes the journal refuse, from now until [`Self::lift`], to give `column` of `table` a
    /// filesystem where it holds none: a record decided by its numbers can then be checked and
    /// found right, and cannot be settled.
    ///
    /// # Panics
    ///
    /// Panics when the journal refuses the trigger.
    pub fn impose(self, journal: &rusqlite::Connection, table: &str, column: &str) {
        let action = match self {
            Self::Fails => "RAISE(ABORT, 'the journal cannot be written')",
            Self::FindsNothing => "RAISE(IGNORE)",
        };
        journal
            .execute_batch(&format!(
                "CREATE TRIGGER refuse_{column} BEFORE UPDATE OF {column} ON {table}
                   WHEN OLD.{column} IS NULL AND NEW.{column} IS NOT NULL
                 BEGIN SELECT {action}; END"
            ))
            .expect("the journal takes the trigger");
    }

    /// Ends what [`Self::impose`] made for `column`.
    ///
    /// # Panics
    ///
    /// Panics when the journal refuses.
    pub fn lift(journal: &rusqlite::Connection, column: &str) {
        journal
            .execute_batch(&format!("DROP TRIGGER refuse_{column}"))
            .expect("the journal drops the trigger");
    }
}
