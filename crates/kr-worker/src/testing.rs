//! The shell a test drives, on whichever machine the test is running on.
//!
//! A worker's own behaviour - the terminal it creates, what it drains, what it owns, what it
//! closes - is the same whatever runs inside the terminal. The tests that check it need a program
//! that prints, echoes and waits on demand, and they have always spelled that as a POSIX script
//! given to `/bin/sh`. Windows has no such path, so every one of those tests failed there at the
//! launch rather than at anything it meant to check.
//!
//! So the script stays and the interpreter is resolved per machine. On Unix it is `/bin/sh`. On
//! Windows it is the POSIX shell Git for Windows installs, which is a prerequisite of the Windows
//! test machine and ships with the GitHub-hosted Windows runners; `docs/host/README.md` says so.
//! A machine without one fails loudly rather than skipping quietly, because a suite that says it
//! passed while running nothing is worse than one that says what it is missing.
//!
//! What this module is *not* is the Windows qualification. A POSIX script proves that the
//! pseudo-console carries a console application's bytes; it says nothing about PowerShell, the
//! shell the product actually launches there. That is `crates/kr-worker/tests/windows.rs`, which
//! drives PowerShell 7 itself.

use crate::pty::ShellCommand;
use crate::session::{InputBatch, Session};

/// Takes every batch queued for the program's input that may be written now, in the order it was
/// queued, from a session that a harness drives by hand with no writer behind it.
///
/// This is the one door a harness outside this crate uses to reach into a session's input queue.
/// The room stays charged for what is taken until [`settle_written_input`] gives it back, as the
/// terminal's writer gives back what it has written. No program of the product calls it, and
/// nothing in this crate's own code does: it exists so that a harness builds against the worker
/// with no feature of the worker in its dependencies. What else such a harness needs of the queue
/// comes through this module too.
pub fn take_pending_input(session: &mut Session) -> Vec<InputBatch> {
    session.take_pending_input()
}

/// The environment every test shell is given.
///
/// `TERM` because the engine reads it, an empty `PS1` because a prompt in the output would be
/// noise in an assertion, and a `PATH` that finds the utilities the scripts use.
fn environment() -> Vec<(String, String)> {
    #[cfg_attr(
        not(windows),
        expect(unused_mut, reason = "only Windows adds to this list")
    )]
    let mut environment = vec![
        ("TERM".to_owned(), "xterm-256color".to_owned()),
        ("PS1".to_owned(), String::new()),
        ("PATH".to_owned(), search_path()),
    ];
    // What a program on this platform needs before it can start at all. The environment is
    // replaced outright rather than inherited, and a Windows process without these does not find
    // its own system directory, its temporary directory or its user's profile.
    #[cfg(windows)]
    for name in [
        "SystemRoot",
        "SystemDrive",
        "windir",
        "TEMP",
        "TMP",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "COMSPEC",
        "PATHEXT",
        "NUMBER_OF_PROCESSORS",
        "PROCESSOR_ARCHITECTURE",
    ] {
        if let Ok(value) = std::env::var(name) {
            environment.push((name.to_owned(), value));
        }
    }
    environment
}

/// Builds the command that runs one POSIX script as a session's root shell.
///
/// On Windows the first call in a process also starts the copy of the shell that process keeps
/// running, as [`posix_shell`] says.
///
/// # Panics
///
/// Panics when this machine has no POSIX shell, naming what to install, and on Windows when the
/// copy to be kept does not start. A test that quietly did nothing instead would report a pass it
/// never earned.
#[must_use]
pub fn posix_script(script: &str) -> ShellCommand {
    ShellCommand {
        program: posix_shell(),
        arguments: vec!["-c".to_owned(), script.to_owned()],
        cwd: working_directory(),
        environment: environment(),
        expected_start: None,
    }
}

/// A path as one single-quoted word of the POSIX shell a test session is given, whatever
/// characters it holds.
///
/// Inside single quotes every character stands for itself except the quote, which ends them, so a
/// quote in the path is closed over, given as an escaped quote of its own, and reopened. On Windows
/// its separators are forward slashes: the command line that shell is given reads a pair of
/// backslashes inside a quoted argument as one, so a UNC prefix would lose one of its two. The
/// backslash of an escaped quote stands alone before a quote, which that reading keeps. The line is
/// text, as the session's environment and the keys typed into it are, so a path that is not text is
/// refused rather than quoted as some other path its lossy spelling would name.
///
/// # Panics
///
/// Panics when the path is not valid UTF-8.
#[must_use]
pub fn shell_quoted(path: &std::path::Path) -> String {
    let text = path.to_str().unwrap_or_else(|| {
        panic!(
            "{} is not UTF-8, and a shell line, the keys typed into a session and its \
             environment are all text, so a test cannot put it in one",
            path.display()
        )
    });
    shell_word(&if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.to_owned()
    })
}

/// Text as one single-quoted word of a POSIX shell, whatever it holds.
///
/// For a command that is itself handed to a shell as one argument (`sh -c`, a remote command): the
/// quotes inside it, those [`shell_quoted`] puts round a path included, are closed over, given as
/// escaped quotes of their own and reopened, so the inner shell receives the command as written.
#[must_use]
pub fn shell_word(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Returns the path of this machine's POSIX shell.
///
/// On Windows the first call in a process also starts one copy of the shell and keeps it running
/// until the process ends: the shells a test starts together then find the table of mounts they
/// share already made.
///
/// # Panics
///
/// Panics when there is none, naming what to install, and on Windows when the copy to be kept does
/// not start.
#[must_use]
pub fn posix_shell() -> String {
    let shell = find_posix_shell().unwrap_or_else(|| {
        panic!(
            "this machine has no POSIX shell to run a test script with. On Windows the one these \
             tests use is the shell Git for Windows installs, at \
             C:\\Program Files\\Git\\usr\\bin\\sh.exe; install Git for Windows or put an sh.exe \
             on PATH. See docs/host/README.md."
        )
    });
    #[cfg(windows)]
    keep_one_shell_running(&shell);
    shell
}

/// The copy of the POSIX shell a test process keeps running, once it has started one.
#[cfg(windows)]
static KEPT_SHELL: std::sync::OnceLock<std::sync::Mutex<std::process::Child>> =
    std::sync::OnceLock::new();

/// Starts one copy of the POSIX shell, alone, and keeps it running for as long as this process
/// does, so that a test process that starts many sessions at once does not start them into a
/// Windows that has no copy running.
///
/// Git for Windows' shell keeps the table of its mounts in memory every copy of it shares. The
/// first copy to start makes the table and the last to end takes it away. When a dozen sessions
/// start their shells together and no copy is running, some of the shells stop about fifteen
/// seconds after they start, with `add_item ... failed, errno 1` as all they write and none of
/// their script run. Starting a dozen plain copies together with none running did not do this, so
/// something of how a session starts its shell is part of it. A copy started first, on its own,
/// leaves every later one to find the table made.
///
/// The copy waits for a line its parent never sends. It ends when this process does, by whatever
/// way that is, because the pipe it reads closes with it.
///
/// # Panics
///
/// Panics, with what the copy wrote, when it does not start.
#[cfg(windows)]
fn keep_one_shell_running(shell: &str) {
    use std::io::BufRead as _;
    use std::process::Stdio;
    use std::time::Duration;

    KEPT_SHELL.get_or_init(|| {
        let mut child = std::process::Command::new(shell)
            .args(["-c", "echo kept; read line"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|error| panic!("the shell {shell} would not start: {error}"));
        let stdout = child.stdout.take().expect("the shell's output is piped");
        let (sender, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            let _ = std::io::BufReader::new(stdout).read_line(&mut line);
            let _ = sender.send(line);
        });
        match received.recv_timeout(Duration::from_secs(60)) {
            Ok(line) if line.trim() == "kept" => std::sync::Mutex::new(child),
            _ => {
                let _ = child.kill();
                let said = child
                    .wait_with_output()
                    .map(|output| String::from_utf8_lossy(&output.stderr).into_owned())
                    .unwrap_or_default();
                panic!("the shell {shell} did not start and keep running: {said}");
            }
        }
    });
}

/// Whether the copy of the shell this process keeps is running.
#[cfg(all(windows, test))]
#[must_use]
fn kept_shell_is_running() -> bool {
    KEPT_SHELL.get().is_some_and(|child| {
        child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .try_wait()
            .is_ok_and(|status| status.is_none())
    })
}

#[cfg(unix)]
fn find_posix_shell() -> Option<String> {
    std::path::Path::new("/bin/sh")
        .exists()
        .then(|| "/bin/sh".to_owned())
}

/// Finds the POSIX shell Git for Windows installs.
///
/// Its own directory is deliberately *not* put on `PATH`: it holds Unix-named utilities that
/// shadow Windows ones, and a session that inherited it would not be the session the product
/// creates. The shell finds its own utilities through the path its `PATH` carries.
#[cfg(windows)]
fn find_posix_shell() -> Option<String> {
    for root in windows_git_roots() {
        let candidate = root.join("usr").join("bin").join("sh.exe");
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    which_on_path("sh.exe")
}

/// The places Git for Windows installs itself.
#[cfg(windows)]
fn windows_git_roots() -> Vec<std::path::PathBuf> {
    let mut roots = Vec::new();
    // The command line's own `git.exe` is the most direct answer: its parent is `<root>\cmd` or
    // `<root>\bin`, so the root is one level above that.
    if let Some(git) = which_on_path("git.exe")
        && let Some(root) = std::path::Path::new(&git)
            .parent()
            .and_then(std::path::Path::parent)
    {
        roots.push(root.to_path_buf());
    }
    for variable in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        if let Some(base) = std::env::var_os(variable) {
            roots.push(std::path::Path::new(&base).join("Git"));
            roots.push(std::path::Path::new(&base).join("Programs").join("Git"));
        }
    }
    roots
}

/// Returns the first `name` on this process's `PATH`.
#[cfg(windows)]
fn which_on_path(name: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join(name))
        .find(|candidate| candidate.is_file())
        .map(|candidate| candidate.to_string_lossy().into_owned())
}

/// The `PATH` a test shell is given.
#[cfg(unix)]
fn search_path() -> String {
    "/usr/bin:/bin".to_owned()
}

/// The `PATH` a test shell is given.
///
/// The POSIX shell's own utility directory, because a script that calls `printf` or `stty` has to
/// find one, followed by the system directory so that a script can still reach a Windows program.
#[cfg(windows)]
fn search_path() -> String {
    let mut directories: Vec<std::path::PathBuf> = Vec::new();
    for root in windows_git_roots() {
        let utilities = root.join("usr").join("bin");
        if utilities.is_dir() && !directories.contains(&utilities) {
            directories.push(utilities);
        }
    }
    if let Some(root) = std::env::var_os("SystemRoot") {
        directories.push(std::path::Path::new(&root).join("System32"));
    }
    std::env::join_paths(directories).map_or_else(
        |_| String::new(),
        |joined| joined.to_string_lossy().into_owned(),
    )
}

/// The directory a test shell starts in.
#[cfg(unix)]
fn working_directory() -> String {
    "/".to_owned()
}

/// The directory a test shell starts in.
///
/// The system drive's root, which is the nearest thing this platform has to `/`: it exists, it is
/// readable, and it is not the build tree.
#[cfg(windows)]
fn working_directory() -> String {
    std::env::var("SystemDrive").map_or_else(|_| "C:\\".to_owned(), |drive| format!("{drive}\\"))
}

/// Builds the command that runs one PowerShell command as a session's root shell.
///
/// PowerShell 7 is the shell this product launches on Windows, so a test about *that* shell asks
/// for it by name rather than taking whatever `powershell` resolves to, which is Windows
/// PowerShell 5.1 and a different reader with a different module.
///
/// # Panics
///
/// Panics when PowerShell 7 is not installed, naming what to install.
#[cfg(windows)]
#[must_use]
pub fn powershell_command(command: &str) -> ShellCommand {
    ShellCommand {
        program: powershell(),
        arguments: vec![
            "-NoLogo".to_owned(),
            "-NoProfile".to_owned(),
            "-NonInteractive".to_owned(),
            "-Command".to_owned(),
            command.to_owned(),
        ],
        cwd: working_directory(),
        environment: environment(),
        expected_start: None,
    }
}

/// Returns the path of PowerShell 7.
///
/// # Panics
///
/// Panics when it is not installed, naming what to install.
#[cfg(windows)]
#[must_use]
pub fn powershell() -> String {
    find_powershell().unwrap_or_else(|| {
        panic!(
            "PowerShell 7 is not installed on this machine. It is the shell this product launches \
             on Windows and the one these tests qualify; install it from \
             https://aka.ms/powershell or with `winget install Microsoft.PowerShell`. See \
             docs/host/README.md."
        )
    })
}

#[cfg(windows)]
fn find_powershell() -> Option<String> {
    if let Some(found) = which_on_path("pwsh.exe") {
        return Some(found);
    }
    for variable in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(base) = std::env::var_os(variable) {
            let candidate = std::path::Path::new(&base)
                .join("PowerShell")
                .join("7")
                .join("pwsh.exe");
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A path that is not UTF-8 is refused, rather than quoted as the other path its lossy
    /// spelling would name. The path is only a value here: no file system is asked to hold it.
    #[cfg(unix)]
    #[test]
    #[should_panic(expected = "is not UTF-8")]
    fn a_path_that_is_not_text_is_refused_rather_than_quoted() {
        use std::os::unix::ffi::OsStringExt as _;

        let path = std::path::PathBuf::from(std::ffi::OsString::from_vec(
            b"/tmp/kr-probes-\xff/bin/kr-probe".to_vec(),
        ));
        let _ = shell_quoted(&path);
    }

    #[test]
    fn this_machine_has_a_posix_shell_to_run_a_script_with() {
        // The message is the point: a machine without one is told what to install rather than
        // left with a suite that passed by doing nothing.
        let shell = posix_shell();
        assert!(
            std::path::Path::new(&shell).exists(),
            "{shell} is a path that exists"
        );
    }

    /// A process that starts shells keeps one copy running beside them, so that the copies it
    /// starts together find the shell's shared tables made.
    #[cfg(windows)]
    #[test]
    fn a_process_that_starts_shells_keeps_one_copy_of_the_shell_running() {
        let _ = posix_shell();
        assert!(
            kept_shell_is_running(),
            "no copy of the shell is kept running"
        );
    }

    #[test]
    fn a_script_shell_starts_in_a_directory_that_is_not_the_build_tree() {
        let command = posix_script("exit 0");
        let cwd = std::path::Path::new(&command.cwd);
        assert!(cwd.is_dir(), "{} is a directory", command.cwd);
        assert_ne!(
            std::env::current_dir().ok().as_deref(),
            Some(cwd),
            "a session never starts where the test process is building"
        );
        assert!(
            command
                .environment
                .iter()
                .any(|(name, value)| name == "PATH" && !value.is_empty()),
            "a script can find the utilities it calls"
        );
    }
}

/// A stop this host's own tests arm inside one step of the worker, and the way back out of it.
///
/// A test cannot otherwise stand in the middle of a commit, a pass of maintenance or a hold of the
/// session, which is where a keystroke's wait is most exposed to whatever the disk is doing. The
/// step calls [`Stall::stand`] at the moment the test wants it stopped; the test arms the stall
/// before it starts the step, learns that the step has arrived, and lets it go. The stop fires
/// once. Compiled away in every shipped build.
#[cfg(feature = "testing")]
#[derive(Debug, Default)]
pub struct Stall {
    armed: std::sync::Mutex<Option<Armed>>,
}

/// A stop that is armed: where it says it has arrived, what lets it go, and whether the thread
/// that stands in it is handed back to its runtime.
#[cfg(feature = "testing")]
type Armed = (
    tokio::sync::oneshot::Sender<()>,
    std::sync::mpsc::Receiver<()>,
    bool,
);

#[cfg(feature = "testing")]
impl Stall {
    /// Arms the stop, and returns the end that says the step has arrived and the end that lets it
    /// go. Dropping the second lets it go too.
    #[must_use]
    pub fn arm(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.arm_for(true)
    }

    /// Arms the stop as a call that blocks its thread and hands nothing off, which is what a
    /// commit to a busy disk does, and returns the same two ends.
    #[must_use]
    pub fn arm_blocking(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.arm_for(false)
    }

    fn arm_for(
        &self,
        hands_off: bool,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (arrived, watch) = tokio::sync::oneshot::channel();
        let (release, go) = std::sync::mpsc::channel();
        *self
            .armed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, go, hands_off));
        (watch, release)
    }

    /// Returns whether a stop is armed and has not fired.
    #[must_use]
    pub fn is_armed(&self) -> bool {
        self.armed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    /// Stands here until the stop is let go, where one is armed.
    ///
    /// The wait holds a thread of the runtime the step runs on. A task that thread has just
    /// spawned waits in a slot only that thread runs from, so a wait that simply blocked would
    /// leave that task, and whatever needs it, behind the release. Unless it was armed as a call
    /// that blocks its thread, the thread hands what it holds to another before it blocks. A
    /// runtime that is not multi-threaded has nothing to hand it to, and there the wait only
    /// blocks.
    pub fn stand(&self) {
        let armed = self
            .armed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let Some((arrived, go, hands_off)) = armed else {
            return;
        };
        let _ = arrived.send(());
        let wait = move || {
            let _ = go.recv();
        };
        let several = hands_off
            && tokio::runtime::Handle::try_current().is_ok_and(|runtime| {
                runtime.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
            });
        if several {
            tokio::task::block_in_place(wait);
        } else {
            wait();
        }
    }
}

/// The boot epoch of the clock [`order_stamp`] reads, which a test compares a stored stamp with.
#[cfg(feature = "testing")]
pub const ORDER_STAMP_BOOT_EPOCH: u64 = 0x0102_0304_0506_0708;

/// The order clock a test hands a broker or a session, reading `clock` in the boot
/// [`ORDER_STAMP_BOOT_EPOCH`] names. This is the one way a test makes the clock the worker's
/// notices are stamped from.
#[cfg(feature = "testing")]
#[must_use]
pub fn order_clock(
    clock: std::sync::Arc<dyn kr_ipc::clock::SharedClock>,
) -> crate::production::OrderClock {
    crate::production::OrderClock::new(
        clock,
        kr_protocol::ids::BootEpoch::new(ORDER_STAMP_BOOT_EPOCH),
    )
}

/// A stamp of the order counter at `reading_ms` milliseconds into the boot
/// [`ORDER_STAMP_BOOT_EPOCH`] names, made as the worker makes one: by reading a clock that stands
/// there. This is the one way a test makes the stamp a record is stored with.
#[cfg(feature = "testing")]
#[must_use]
pub fn order_stamp(reading_ms: u64) -> crate::production::OrderStamp {
    let clock = kr_ipc::clock::ManualSharedClock::new();
    clock.advance(std::time::Duration::from_millis(reading_ms));
    order_clock(std::sync::Arc::new(clock)).stamp()
}

/// One read of a [`WatchedClock`]'s order counter: what it returned, and whether the queue the
/// clock watches was empty at that moment, where it watches one.
#[cfg(feature = "testing")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OrderRead {
    /// What the read returned.
    pub reading: u64,
    /// Whether the watched queue held nothing when the read was made.
    pub queue_was_empty: Option<bool>,
}

/// A clock that gives each read of its order counter a reading of its own, and records the read
/// with whether a queue of notices was empty at that moment. A notice's stamp is read before the
/// notice is in the queue, so a read that finds the queue empty is one that came first.
#[cfg(feature = "testing")]
#[derive(Debug, Default)]
pub struct WatchedClock {
    queue: Option<std::sync::Arc<crate::notices::SessionNotices>>,
    reads: std::sync::Mutex<Vec<OrderRead>>,
}

#[cfg(feature = "testing")]
impl WatchedClock {
    /// The readings it gives start here and grow by one at each read.
    pub const FIRST_READING: u64 = 40_000;

    /// A clock that watches `queue`, where there is one.
    #[must_use]
    pub fn new(
        queue: Option<std::sync::Arc<crate::notices::SessionNotices>>,
    ) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            queue,
            reads: std::sync::Mutex::default(),
        })
    }

    /// Every read of the order counter, in the order they were made.
    #[must_use]
    pub fn reads(&self) -> Vec<OrderRead> {
        self.reads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[cfg(feature = "testing")]
impl kr_ipc::clock::SharedClock for WatchedClock {
    fn boot_elapsed_ms(&self) -> u64 {
        0
    }

    fn order_elapsed_ms(&self) -> u64 {
        // The queue is read before the log is taken: its lock is a leaf and holds no other.
        let queue_was_empty = self.queue.as_ref().map(|queue| queue.is_empty());
        let mut reads = self
            .reads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let reading = Self::FIRST_READING + reads.len() as u64;
        reads.push(OrderRead {
            reading,
            queue_was_empty,
        });
        reading
    }
}

/// Where this crate's own unit tests hold an opener of a store inside the guarded add of the two
/// evidence columns, and what the opener says on its way. It exists only in the crate's test
/// build, so no shipped program and no program of another crate holds it.
///
/// Two openers that both find a column absent are the case a test cannot reach by running two opens
/// and hoping they overlap, so the add reports each place it passes to the thread that was given a
/// hold, and stands at the one place the test names until the test lets it go. Only a thread that
/// was given a hold reports or stands; every other thread passes through unchanged.
#[cfg(test)]
pub mod evidence_add {
    use std::cell::RefCell;
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::thread::JoinHandle;

    /// A place the guarded add reports.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Place {
        /// The add has been called and has asked the store for nothing yet.
        Entered,
        /// The add has found this column absent and has not added it.
        FoundAbsent(&'static str),
        /// The add waits for the write lock that another connection holds.
        WaitsForTheLock,
    }

    /// What a thread that was given a hold reports to, and what lets it go.
    struct Hold {
        stands_at: Option<Place>,
        said: Sender<Place>,
        go: Receiver<()>,
    }

    thread_local! {
        static HOLD: RefCell<Option<Hold>> = const { RefCell::new(None) };
    }

    /// Says that this thread has reached `place`, and stands there when the test asked it to.
    ///
    /// A hold stands once: the first arrival at its place waits for the test, and a later one
    /// passes.
    pub(crate) fn reached(place: Place) {
        HOLD.with(|hold| {
            let mut hold = hold.borrow_mut();
            let Some(hold) = hold.as_mut() else {
                return;
            };
            let _ = hold.said.send(place);
            if hold.stands_at == Some(place) {
                hold.stands_at = None;
                let _ = hold.go.recv();
            }
        });
    }

    /// Whether this thread was given a hold.
    pub(crate) fn this_thread_is_held() -> bool {
        HOLD.with(|hold| hold.borrow().is_some())
    }

    /// Starts the add's write transaction with the call the add itself makes, `begin`, except that
    /// the connection does not wait inside the store for a lock that another connection holds: the
    /// call is asked again, and each time it finds the lock taken this says so, so that a test can
    /// tell a second opener that waits for the first from one that has gone on. The pause between
    /// two asks is the wait the store's own busy handling makes.
    pub(crate) fn asks_for_the_write_lock<'c>(
        connection: &'c rusqlite::Connection,
        begin: impl Fn() -> rusqlite::Result<rusqlite::Transaction<'c>>,
    ) -> rusqlite::Result<rusqlite::Transaction<'c>> {
        connection.busy_timeout(std::time::Duration::ZERO)?;
        let mut asked = 0_u32;
        let began = loop {
            match begin() {
                Err(rusqlite::Error::SqliteFailure(error, _))
                    if error.code == rusqlite::ErrorCode::DatabaseBusy && asked < 5_000 =>
                {
                    asked += 1;
                    reached(Place::WaitsForTheLock);
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                other => break other,
            }
        };
        connection.busy_timeout(kr_flush::release::PATIENCE)?;
        began
    }

    /// An opener that runs on a thread of its own and is held at one place of the add.
    #[derive(Debug)]
    pub struct Held<T> {
        said: Receiver<Place>,
        go: Sender<()>,
        thread: JoinHandle<T>,
    }

    impl<T: Send + 'static> Held<T> {
        /// Runs `open` on a new thread that stands at `stands_at` the first time it arrives there,
        /// when a place is given, and reports each place it passes.
        #[must_use]
        pub fn start(stands_at: Option<Place>, open: impl FnOnce() -> T + Send + 'static) -> Self {
            let (said_to_the_test, said) = channel();
            let (go, go_here) = channel();
            let thread = std::thread::spawn(move || {
                HOLD.with(|hold| {
                    *hold.borrow_mut() = Some(Hold {
                        stands_at,
                        said: said_to_the_test,
                        go: go_here,
                    });
                });
                let opened = open();
                HOLD.with(|hold| hold.borrow_mut().take());
                opened
            });
            Self { said, go, thread }
        }

        /// Waits until the opener has said it is at one of `places`, and returns which. It returns
        /// nothing when the opener ended before it was at any of them.
        pub fn until_at_one_of(&self, places: &[Place]) -> Option<Place> {
            loop {
                match self.said.recv() {
                    Ok(place) if places.contains(&place) => return Some(place),
                    Ok(_) => {}
                    Err(_) => return None,
                }
            }
        }

        /// Lets the opener go on from the place it stands at.
        pub fn let_go(&self) {
            let _ = self.go.send(());
        }

        /// Waits for the opener to end, letting it go first if it still stands, and returns what
        /// the open returned.
        ///
        /// # Panics
        ///
        /// Panics when the opener's thread did.
        pub fn finish(self) -> T {
            let Self { go, thread, .. } = self;
            drop(go);
            thread
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        }
    }
}

/// One write the terminal's writer made to the pseudo-terminal.
#[cfg(feature = "testing")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalWrite {
    /// When the write returned.
    pub at: std::time::Instant,
    /// What the terminal took.
    pub bytes: Vec<u8>,
    /// Whether the bytes belong to a lease's input. The terminator the writer adds when a lease
    /// ended inside a paste, and the host's own answers, do not.
    pub of_a_lease: bool,
}

/// What the terminal's writer wrote, as the writer saw it.
///
/// It is the one observation of a keystroke reaching the application that does not depend on
/// what the pseudo-terminal does with it afterwards: a Windows pseudo-console holds a lone Escape
/// back, because it cannot tell it from the start of a sequence, so the application does not see
/// one for a while whatever the host did.
#[cfg(feature = "testing")]
#[derive(Debug, Default)]
pub struct TerminalWrites {
    log: std::sync::Mutex<Vec<TerminalWrite>>,
    of_a_lease: std::sync::atomic::AtomicBool,
    /// How many batches of a lease's keys have entered the input domain's queue, whether the
    /// writer wrote them or dropped them.
    lease_batches_queued: std::sync::atomic::AtomicU64,
    /// Whether the terminal refuses every write, as a pseudo-terminal does whose other end is gone.
    failing: std::sync::atomic::AtomicBool,
}

#[cfg(feature = "testing")]
impl TerminalWrites {
    /// Says whether the batch the writer is on belongs to a lease.
    pub(crate) fn of_a_lease(&self, yes: bool) {
        self.of_a_lease
            .store(yes, std::sync::atomic::Ordering::Release);
    }

    /// Counts one batch of a lease's keys that entered the queue for the terminal.
    pub(crate) fn queued_a_lease_batch(&self) {
        self.lease_batches_queued
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }

    /// Returns how many batches of a lease's keys have entered the queue so far.
    #[must_use]
    pub fn lease_batches_queued(&self) -> u64 {
        self.lease_batches_queued
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Makes every write from now on fail, which is how a test ends the terminal's writer on a
    /// platform whose pseudo-terminal would still take the bytes.
    pub(crate) fn fail_from_now_on(&self) {
        self.failing
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// Returns whether the terminal refuses writes.
    pub(crate) fn is_failing(&self) -> bool {
        self.failing.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Keeps one write.
    pub(crate) fn record(&self, bytes: &[u8]) {
        let entry = TerminalWrite {
            at: std::time::Instant::now(),
            bytes: bytes.to_vec(),
            of_a_lease: self.of_a_lease.load(std::sync::atomic::Ordering::Acquire),
        };
        self.log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(entry);
    }

    /// Returns every write so far, in the order they were made.
    #[must_use]
    pub fn all(&self) -> Vec<TerminalWrite> {
        self.log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// A session that is closed when this is dropped, on Unix.
///
/// A session that is only dropped is not ended in the way a close ends it: the shell and the
/// controller's link to the worker go on until the runtime is dropped. A fixture keeps this as a
/// field declared before its directory, so that the close is asked for before the directory is
/// removed. The close is asked for and not waited for: its own steps end the session's work, and
/// the journal is let go of when the last handle to the runtime goes, which is what the removal of
/// the directory is tried again for.
#[cfg(feature = "testing")]
pub struct ClosedOnDrop(Option<std::sync::Arc<crate::runtime::SessionRuntime>>);

#[cfg(feature = "testing")]
impl ClosedOnDrop {
    /// Closes `runtime`'s session when this is dropped, on Unix alone. On Windows the shell ends
    /// with the job that holds it when the session is dropped, and a close would keep the session's
    /// journal open through its two-second drain, which is as long as the removal of a directory
    /// is tried again.
    #[must_use]
    pub fn of(runtime: &std::sync::Arc<crate::runtime::SessionRuntime>) -> Self {
        Self(cfg!(unix).then(|| std::sync::Arc::clone(runtime)))
    }

    /// Keeps this from closing the session when it is dropped, for a fixture that hands the
    /// session to another. A disarmed session ends with its runtime and writes no closure.
    pub fn disarm(&mut self) {
        self.0 = None;
    }
}

#[cfg(feature = "testing")]
impl Drop for ClosedOnDrop {
    fn drop(&mut self) {
        // A case that failed may have left the session's lock poisoned, and a panic in a drop
        // while another is unwinding ends the process.
        if std::thread::panicking() {
            return;
        }
        if let Some(runtime) = self.0.take() {
            runtime
                .close(kr_protocol::session::ClosureReason::CloseRequested)
                .1
                .release();
        }
    }
}

/// Installs on `connection` a handler for the time it waits on another connection's lock: it says
/// once that the wait has begun, then waits on. Returns the end that carries the signal.
///
/// A step that waits for the writer's lock has asked everything it asks before the lock and has
/// asked nothing after it, so a test that holds the lock from a second connection learns from the
/// signal that the step stands exactly there. The handler replaces the connection's own busy
/// timeout, for the one test that arms it. Compiled away in every shipped build.
#[cfg(feature = "testing")]
pub fn signal_next_lock_wait(
    connection: &mut rusqlite::Connection,
) -> tokio::sync::oneshot::Receiver<()> {
    let (waiting, signal) = tokio::sync::oneshot::channel();
    let mut waiting = Some(waiting);
    connection
        .busy_handler(Some(move |attempt: i32| {
            if let Some(waiting) = waiting.take() {
                let _ = waiting.send(());
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
            attempt < 120_000
        }))
        .expect("a busy handler is set");
    signal
}

/// Settles batches that a test took out of a session's queue with
/// [`take_pending_input`], as the terminal's writer settles batches it has written whole.
///
/// This is test support for a harness that plays the terminal's writer. A session with no writer
/// to take its queue leaves everything taken charged to the room: the entry and its bytes, the
/// answer's place among the host's own answers, the bytes still counted as unwritten, and a
/// lease's queued bytes. The harness calls this once it has read what it took, so that a long
/// exchange meets the bounds the product keeps and not the bounds of a queue that is never
/// emptied. No program of the product calls it.
pub fn settle_written_input(session: &Session, batches: &[InputBatch]) {
    let shared = session.input();
    let domain = shared.lock();
    for batch in batches {
        domain.settle_written(batch);
    }
}

// What a harness that drives the descriptor receipt or the helper by hand names: the control
// buffer's size, what the receipt answers and why it refuses, and the helper with the rooms, the
// reservations and the readings of its calls. No program of the product reads them through this
// module.
#[cfg(all(unix, feature = "testing"))]
pub use crate::acp::ops::seams::{CreationSeams, Installed as CreationSeamsInstalled};
#[cfg(all(unix, feature = "testing"))]
pub use crate::acp::receipt::seam::Armed as ReceiptPauseArmed;
#[cfg(unix)]
pub use crate::acp::receipt::{RIGHTS_ROOM, Received, Refusal};
#[cfg(feature = "testing")]
pub use crate::helper::ThreadFault;
pub use crate::helper::{Ends, HELPER_ROOM, Helper, Reading, Refused, Reservation, Rooms, Within};
#[cfg(feature = "testing")]
pub use pauses::{PAUSE_MAX, Pause, Releasing, StartLockHold};

/// Makes a helper that draws on rooms of its own, for a harness that drives the descriptor receipt
/// by hand.
#[must_use]
pub fn helper() -> Helper {
    Helper::new(&Rooms::new(HELPER_ROOM))
}

/// A runtime that a harness owns, which ends in a bounded time however a task of its own behaves.
///
/// Dropping a runtime waits for every blocking task it holds, and a task that waits for something
/// that never comes holds the drop for good. This one gives its blocking tasks [`RUNTIME_END`] and
/// then lets the process carry them.
#[cfg(feature = "testing")]
#[derive(Debug)]
pub struct OwnedRuntime {
    runtime: Option<tokio::runtime::Runtime>,
}

#[cfg(feature = "testing")]
impl OwnedRuntime {
    /// Makes a runtime with one worker thread.
    ///
    /// # Panics
    ///
    /// Panics when the runtime cannot be built.
    #[must_use]
    pub fn new() -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("a runtime");
        Self {
            runtime: Some(runtime),
        }
    }

    /// Runs `work` on the runtime's pool of blocking threads.
    ///
    /// # Panics
    ///
    /// Panics after the runtime has been dropped, which cannot be reached through `&self`.
    pub fn spawn_blocking(&self, work: impl FnOnce() + Send + 'static) {
        let runtime = self.runtime.as_ref().expect("the runtime is alive");
        drop(runtime.spawn_blocking(work));
    }
}

#[cfg(feature = "testing")]
impl Drop for OwnedRuntime {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(RUNTIME_END);
        }
    }
}

#[cfg(feature = "testing")]
impl Default for OwnedRuntime {
    fn default() -> Self {
        Self::new()
    }
}

/// How long an [`OwnedRuntime`] waits for its blocking tasks when it is dropped.
#[cfg(feature = "testing")]
pub const RUNTIME_END: std::time::Duration = std::time::Duration::from_secs(5);

/// Receives one hand-over from `socket` as the receipt does, for a harness that drives the receipt
/// by hand. `rights_room` is the size of the control buffer, in descriptors; [`RIGHTS_ROOM`] is the
/// one the worker uses.
///
/// # Errors
///
/// Returns the reason the receipt took no descriptor.
#[cfg(unix)]
pub async fn receive_descriptors(
    socket: &tokio::net::UnixStream,
    helper: &Helper,
    deadline: tokio::time::Instant,
    rights_room: usize,
) -> Result<Received, Refusal> {
    crate::acp::receipt::receive(socket, helper, deadline, rights_room).await
}

/// What a launcher's first frame said, for a harness that reads a connection's opening by hand: the
/// wire version, the release, and the hello as it was sent. Answers nothing for any other opening.
#[cfg(unix)]
#[must_use]
pub fn presented_launcher(
    opening: &crate::broker::attach::Opening,
) -> Option<(u32, Option<String>, serde_json::Value)> {
    match opening {
        crate::broker::attach::Opening::Acp(presented) => {
            let (wire, release) = presented.build();
            Some((wire, release.map(str::to_owned), presented.hello().clone()))
        }
        _ => None,
    }
}

/// Holds the receipt still while it reads, after the read and before the last descriptor is marked
/// close-on-exec, until `pause` is released or the returned value is dropped, for a harness.
#[cfg(all(unix, feature = "testing"))]
#[must_use]
pub fn arm_receipt_pause(pause: std::sync::Arc<Pause>) -> ReceiptPauseArmed {
    crate::acp::receipt::seam::arm(pause)
}

/// Holds the creations of the program at `program` at `seams`, until the returned value is
/// dropped, for a harness. A creation of any other program is not held.
#[cfg(all(unix, feature = "testing"))]
#[must_use]
pub fn install_creation_seams(
    program: &std::path::Path,
    seams: CreationSeams,
) -> CreationSeamsInstalled {
    crate::acp::ops::seams::install(program, seams)
}

/// How many callers have found the start lock held, each counted once, for a harness. A case reads
/// it before and after, and takes the difference.
#[cfg(feature = "testing")]
#[must_use]
pub fn start_lock_busy() -> usize {
    crate::inheriting::busy()
}

/// The start lock held by a harness that stands in for a launch's window. It is never `Send`, and
/// the lock is let go of when it is dropped.
#[cfg(windows)]
#[derive(Debug)]
pub struct StartWindow {
    _guard: crate::inheriting::StartGuard,
}

/// Takes the start lock, waiting for it without a bound, for a harness that holds a launch's window
/// open while it watches a start that must wait for it. Windows only.
#[cfg(windows)]
#[must_use]
pub fn inheriting() -> StartWindow {
    StartWindow {
        _guard: crate::inheriting::inheriting(),
    }
}

#[cfg(feature = "testing")]
mod pauses {
    use std::sync::{Arc, Condvar, Mutex, PoisonError};
    use std::time::Duration;

    /// The longest a [`Pause`] holds the product still, so that a case that fails first leaves no
    /// thread held for good.
    pub const PAUSE_MAX: Duration = Duration::from_secs(10);

    #[derive(Debug, Default)]
    struct State {
        arrived: bool,
        released: bool,
    }

    /// A place where a harness holds the product still, on a `std` condition variable that waits
    /// by `wait_timeout`, never without a bound.
    #[derive(Debug, Default)]
    pub struct Pause {
        state: Mutex<State>,
        changed: Condvar,
    }

    impl Pause {
        /// Makes a pause that holds nothing until the product arrives at it.
        #[must_use]
        pub fn new() -> Arc<Self> {
            Arc::new(Self::default())
        }

        /// Called by the product at the place: says that it arrived, and waits until the pause is
        /// released, at most [`PAUSE_MAX`]. Only the first arrival is held, and a pause that was
        /// released holds nothing.
        pub(crate) fn hold(&self) {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.arrived {
                return;
            }
            state.arrived = true;
            self.changed.notify_all();
            let _ = self
                .changed
                .wait_timeout_while(state, PAUSE_MAX, |state| !state.released)
                .unwrap_or_else(PoisonError::into_inner);
        }

        /// Whether the product has arrived at the place.
        #[must_use]
        pub fn arrived(&self) -> bool {
            self.state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .arrived
        }

        /// Lets the product go on, now and for every later arrival.
        pub fn release(&self) {
            self.state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .released = true;
            self.changed.notify_all();
        }

        /// A value that releases the pause when it is dropped, however the case ends.
        #[must_use]
        pub fn releasing(self: &Arc<Self>) -> Releasing {
            Releasing(Arc::clone(self))
        }
    }

    /// Releases its pause when it is dropped.
    #[derive(Debug)]
    pub struct Releasing(Arc<Pause>);

    impl Drop for Releasing {
        fn drop(&mut self) {
            self.0.release();
        }
    }

    /// A thread of a harness that takes the start lock and holds it, for a case that makes a start
    /// wait for the lock.
    #[derive(Debug)]
    pub struct StartLockHold {
        pause: Arc<Pause>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl StartLockHold {
        /// Starts the thread, which takes the lock and holds it until the hold is released or
        /// [`PAUSE_MAX`] has passed. The lock is taken by then or not at all.
        ///
        /// # Panics
        ///
        /// Panics when the thread cannot be started.
        #[must_use]
        pub fn take() -> Self {
            let pause = Pause::new();
            let held = Arc::clone(&pause);
            let thread = std::thread::Builder::new()
                .name("start-lock-hold".to_owned())
                .spawn(move || {
                    let by = std::time::Instant::now() + PAUSE_MAX;
                    if let Ok(_taken) = crate::inheriting::inheriting_by(by) {
                        held.hold();
                    }
                })
                .expect("a thread for the hold");
            Self {
                pause,
                thread: Some(thread),
            }
        }

        /// Whether the lock is held now.
        #[must_use]
        pub fn taken(&self) -> bool {
            self.pause.arrived()
        }

        /// Lets the lock go.
        pub fn release(&self) {
            self.pause.release();
        }
    }

    impl Drop for StartLockHold {
        fn drop(&mut self) {
            self.pause.release();
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
}
