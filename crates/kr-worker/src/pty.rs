//! The pseudo-terminal and the root shell that runs inside it.
//!
//! Section 7 is explicit about the order: KalaReach creates the pseudo-terminal **before** the
//! root shell starts. A shell that is launched into an existing terminal of the right size prints
//! its first prompt at the real geometry; one that is resized afterwards has already drawn.
//!
//! The worker owns the terminal for the session's whole life. It owns the shell's process group
//! too, which is what makes closure mean something: signalling the group reaches the shell and the
//! children it started, and the recorded process identity keeps a recycled identifier from being
//! mistaken for one of them.

use std::io::{Read, Write};

use kr_protocol::identity::ProcessStartIdentity;
use kr_protocol::session::Dimensions;
#[cfg(windows)]
use portable_pty::CommandBuilder;
#[cfg(unix)]
use portable_pty::native_pty_system;
use portable_pty::{MasterPty, PtySize};

use crate::error::{Result, WorkerError};

mod directory;
#[cfg(windows)]
mod held_start;
#[cfg(unix)]
mod spawn;

/// What to launch as the session's root shell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellCommand {
    /// The executable to run. `SHELL` is set to exactly this path.
    pub program: String,
    /// Its arguments.
    pub arguments: Vec<String>,
    /// The working directory to start in.
    pub cwd: String,
    /// The complete environment, already filtered by [`crate::environment`].
    pub environment: Vec<(String, String)>,
    /// The identities of the directory the shell is to start in and of every directory above it,
    /// nearest first, as the host read them when it placed the session, when it did.
    ///
    /// A start that carries them is refused, before the root shell or any process of the session
    /// exists, unless the directory it opens has the same chain.
    pub expected_start: Option<Vec<kr_transfer::ObjectIdentity>>,
}

/// Returns the directory a session's root shell is to start in and where it came from: the one the
/// create request named, or, when it named none, the root the platform gives
/// ([`kr_transfer::default_start_directory`]), whichever directory the worker itself is in.
///
/// # Errors
///
/// Returns the refusal of a create that names no directory when the system does not say what the
/// default is, in words that say a create that names a directory still works. A create that names
/// one never asks.
pub fn start_directory(
    named: Option<&str>,
) -> Result<(String, kr_protocol::session::WorkingDirectorySource)> {
    use kr_protocol::session::WorkingDirectorySource;

    let Some(named) = named else {
        let default = kr_transfer::default_start_directory()
            .map_err(|error| WorkerError::pty("start the root shell", error))?;
        return Ok((
            default.to_string_lossy().into_owned(),
            WorkingDirectorySource::WorkerDefault,
        ));
    };
    Ok((named.to_owned(), WorkingDirectorySource::CreateRequest))
}

/// How a root shell ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellExit {
    /// The exit code the shell returned.
    pub code: u32,
    /// The signal that ended it, named as the platform names it.
    ///
    /// A signalled exit has no meaningful numeric code on every platform, so the name is what is
    /// recorded. Inventing a number here would put a wrong one in the closure record.
    pub signal: Option<String>,
}

impl ShellExit {
    /// Returns true when a signal ended the shell rather than a normal return.
    #[must_use]
    pub const fn signalled(&self) -> bool {
        self.signal.is_some()
    }
}

/// The session's pseudo-terminal, created before any shell runs.
pub struct Pty {
    master: Box<dyn MasterPty + Send>,
    /// The end the root shell is given, until it is.
    #[cfg(unix)]
    slave: Option<std::os::fd::OwnedFd>,
    /// The control group file the root shell writes itself into before it runs, when it is to be
    /// placed in a group of its own.
    #[cfg(unix)]
    session_procs: Option<std::os::fd::OwnedFd>,
    /// The end the root shell is given, until it is.
    #[cfg(windows)]
    slave: Option<crate::windows::conpty::Slave>,
    /// The event a started read of this terminal's output is signalled on.
    ///
    /// Windows has no readiness to ask a pipe about: what says there is output is the read the
    /// reader already started, and this is how the waiter beside it waits for that read.
    #[cfg(windows)]
    output_event: std::os::windows::io::OwnedHandle,
    /// The console's own input, which the interrupt is written into.
    ///
    /// Separate from the writer the session takes, because an interrupt that queued behind input
    /// an application had stopped reading would be no interrupt at all.
    #[cfg(windows)]
    console_input: std::sync::Arc<crate::windows::conpty::Input>,
    dimensions: Dimensions,
}

impl std::fmt::Debug for Pty {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Pty")
            .field("dimensions", &self.dimensions)
            .field("used", &self.slave.is_none())
            .finish()
    }
}

impl Pty {
    /// Creates the pseudo-terminal at a validated geometry.
    ///
    /// # Errors
    ///
    /// Returns a dimension failure when the geometry violates a constraint, and
    /// [`WorkerError::Pty`] when the terminal cannot be created.
    #[cfg(unix)]
    pub fn open(dimensions: Dimensions) -> Result<Self> {
        dimensions.validate()?;
        let pair = native_pty_system()
            .openpty(pty_size(dimensions))
            .map_err(|error| WorkerError::pty("create the pseudo-terminal", error))?;
        // The terminal answers rather than waits. A read with nothing to read and a write the
        // terminal has no room for both come straight back, which is what lets the loops on either
        // side of it decide what to do next instead of being held inside a system call: the writer
        // can be told the lease it is writing for has ended, and the reader can be stopped. Both
        // wait on the descriptor itself when there is nothing to do.
        answer_rather_than_wait(pair.master.as_ref())?;
        // The shell is started by this host rather than by the terminal library, so that nothing
        // is read from the file system between the last admission of the start and the process
        // ([`spawn`]). The slave end it needs is taken from the master, or opened by the name the
        // master reports where it cannot be taken ([`open_slave`]), while the library's own is
        // still open.
        let slave = open_slave(pair.master.as_ref())?;
        Ok(Self {
            master: pair.master,
            slave: Some(slave),
            session_procs: None,
            dimensions,
        })
    }

    /// Creates the pseudo-console at a validated geometry.
    ///
    /// The pipes are this host's own rather than the terminal library's, because the modes they
    /// need are the ones the boundaries need and a pipe cannot be changed into them afterwards:
    /// what this host writes into answers rather than waits, and what it reads from is overlapped,
    /// so the reader waits on its own read rather than asking again on a timer.
    ///
    /// # Errors
    ///
    /// Returns a dimension failure when the geometry violates a constraint, and
    /// [`WorkerError::Pty`] when the console cannot be created.
    #[cfg(windows)]
    pub fn open(dimensions: Dimensions) -> Result<Self> {
        dimensions.validate()?;
        let (master, slave) = crate::windows::conpty::open(pty_size(dimensions))
            .map_err(|error| WorkerError::pty("create the pseudo-terminal", error))?;
        let output_event = master
            .output_event()
            .map_err(|error| WorkerError::pty("create the pseudo-terminal", error))?;
        let console_input = master.input();
        Ok(Self {
            master: Box::new(master),
            slave: Some(slave),
            output_event,
            console_input,
            dimensions,
        })
    }

    /// Has the next start of the root shell place it in the control group whose `cgroup.procs` this
    /// is, between the fork and the exec, so that nothing it starts is ever outside the group.
    #[cfg(unix)]
    pub fn place_the_shell_in(&mut self, procs: std::os::fd::OwnedFd) {
        self.session_procs = Some(procs);
    }

    /// Returns the geometry the terminal is currently set to.
    #[must_use]
    pub const fn dimensions(&self) -> Dimensions {
        self.dimensions
    }

    /// Starts the root shell inside the terminal, if `admit` allows it.
    ///
    /// On Unix everything the start reads from the file system is read before `admit` is asked,
    /// and nothing is read between its answer and the process: it is the last look at whether the
    /// start may go ahead, such as a look at the clock for a start that is held to a moment. On
    /// Windows the system looks at the directory and for the program as it creates the process,
    /// and a read that waits there can carry the start past its moment, so `admit` is asked a
    /// second time once the process exists and before it runs: a refusal then ends the process
    /// without it having run, and the start fails with it. A start on Windows that carries a chain
    /// also holds the directory open from before the process exists until the shell's status is
    /// collected, compares the chain of the directory it holds before `admit` is asked, gives the
    /// process the path the handle reports, and reads the directory again at the second `admit`: a
    /// directory that is no longer the one it held refuses the start there. `admit` is given
    /// whether the directory
    /// the command named was there, both times. A directory that does not open fails the start,
    /// with words that say why, whether or not `admit` allowed it, and the shell is not started
    /// in another directory instead. A start it refuses before the root shell's process exists
    /// leaves the terminal unused, and the shell can be started in it later; one it refuses
    /// afterwards has handed the terminal to the process it ended.
    ///
    /// The environment is replaced outright rather than inherited: the worker's own environment is
    /// not the session's, and section 7 decides what the session gets.
    ///
    /// # Errors
    ///
    /// Returns what `admit` returns when it refuses, and [`WorkerError::Pty`] when the shell
    /// cannot be started, or when a shell has already been started in this terminal. A shell that
    /// was started and whose identity cannot be read is ended and collected before the launch
    /// returns that refusal.
    pub fn launch(
        &mut self,
        command: &ShellCommand,
        admit: impl FnMut(bool) -> Result<()>,
    ) -> Result<RootShell> {
        self.launch_reading(command, admit, kr_ipc::identity::started_process_identity)
    }

    /// [`Self::launch`], with the reading of the started shell's identity given.
    fn launch_reading(
        &mut self,
        command: &ShellCommand,
        mut admit: impl FnMut(bool) -> Result<()>,
        read_identity: impl FnOnce(u32) -> kr_ipc::Result<ProcessStartIdentity>,
    ) -> Result<RootShell> {
        let running = || WorkerError::pty("start the root shell", "a shell is already running");
        if self.slave.is_none() {
            return Err(running());
        }
        #[cfg(unix)]
        let reads = spawn::Reads::read(command);
        #[cfg(unix)]
        let named_is_there = reads.named_is_there();
        // The chain is held to what the host placed the session by before anything is admitted and
        // before the root shell or any process of the session exists. The worker's own questions to
        // the platform, which a profile bound to a desktop asks earlier, are not given the start
        // path and set no folder, so each starts in the worker's own.
        #[cfg(unix)]
        let start_chain = held_to_the_expected_chain(command, &reads)?;
        #[cfg(windows)]
        let looked_at = directory::look_at(&command.cwd);
        #[cfg(windows)]
        let named_is_there = looked_at.is_ok();
        // A start that carries a chain holds the folder open and compares its chain, before
        // anything is admitted and before any process exists. A folder that is not there fails
        // the start below, in the words every platform gives.
        #[cfg(windows)]
        let held = match (&command.expected_start, &looked_at) {
            (Some(expected), Ok(())) => Some(held_start::HeldStart::hold(&command.cwd, expected)?),
            _ => None,
        };
        admit(named_is_there)?;
        let slave = self.slave.take().ok_or_else(running)?;
        #[cfg(unix)]
        let mut child: Box<dyn portable_pty::Child + Send + Sync> = Box::new(
            spawn::start(&slave, reads, command, self.session_procs.take())
                .map_err(|error| WorkerError::pty("start the root shell", error))?,
        );
        #[cfg(windows)]
        let mut child = {
            // The system reads the directory as it creates the process, and reads a name up to its
            // first NUL: a directory that does not open fails the start here, in the words every
            // platform gives, before the root shell's process exists.
            looked_at.map_err(|error| WorkerError::pty("start the root shell", error))?;
            let mut builder = CommandBuilder::new(&command.program);
            for argument in &command.arguments {
                builder.arg(argument);
            }
            builder.env_clear();
            for (name, value) in &command.environment {
                builder.env(name, value);
            }
            // The process is created in the folder the held handle reports, and a start that holds
            // nothing is created in the folder by the name it was given.
            match &held {
                Some(held) => builder.cwd(held.process_directory()),
                None => builder.cwd(&command.cwd),
            };
            slave
                .start(&builder, || {
                    // The second look at the folder: a lasting substitution of its name is
                    // refused here, and the process that exists ends without having run.
                    if let Some(held) = &held {
                        held.is_still_there()?;
                    }
                    admit(named_is_there)
                })
                .map_err(|failure| match failure {
                    crate::windows::conpty::StartFailure::Os(error) => {
                        WorkerError::pty("start the root shell", error)
                    }
                    crate::windows::conpty::StartFailure::Refused(refusal) => refusal,
                })?
        };
        // The slave descriptor is dropped here. Holding it open would keep the terminal alive
        // after the shell exits, so the read loop would never see end of file and the session
        // would look busy for ever.
        drop(slave);
        // A shell can be gone before this reads it. `exit 0` in a startup file, a shell that cannot
        // open something it needs, a program that is not the shell it was declared to be: all of
        // them run and leave inside the moment between the spawn above and the reading here, and on
        // macOS the kernel then refuses to describe the process at all. That is not a launch
        // failure. The shell ran, and the session it belongs to closes on the root shell's exit
        // through the ordinary sequence, with its status read from the child itself; what this
        // needs is an identity that says so rather than an error that loses it.
        let identity = match child.process_id() {
            Some(pid) => read_identity(pid).map_err(WorkerError::from),
            None => Err(WorkerError::pty(
                "start the root shell",
                "no process identifier",
            )),
        };
        let identity = match identity {
            Ok(identity) => identity,
            // A shell that is running and cannot be recorded would run on with no session to
            // end it.
            Err(refusal) => {
                end_unrecorded(&mut *child);
                return Err(refusal);
            }
        };
        Ok(RootShell {
            child,
            identity,
            process_group: foreground_group(self.master.as_ref()),
            #[cfg(unix)]
            start_chain,
            #[cfg(windows)]
            start_chain: held.as_ref().map(|held| held.chain().to_vec()),
            #[cfg(windows)]
            start_directory: held,
            #[cfg(target_os = "linux")]
            held: None,
            #[cfg(target_os = "linux")]
            collected: false,
            #[cfg(windows)]
            console_input: std::sync::Arc::clone(&self.console_input),
        })
    }

    /// Returns whether the terminal has been handed to a start of the root shell, whether or not
    /// the start went on to create a process, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub const fn was_used(&self) -> bool {
        self.slave.is_none()
    }

    /// Returns a reader for everything the terminal produces.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::Pty`] when the reader cannot be cloned.
    pub fn reader(&self) -> Result<Box<dyn Read + Send>> {
        self.master
            .try_clone_reader()
            .map_err(|error| WorkerError::pty("read the pseudo-terminal", error))
    }

    /// Takes the writer for input.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::Pty`] when the writer has already been taken.
    pub fn writer(&self) -> Result<Box<dyn Write + Send>> {
        self.master
            .take_writer()
            .map_err(|error| WorkerError::pty("write to the pseudo-terminal", error))
    }

    /// Returns a handle that can be waited on until the terminal will take more input.
    ///
    /// `None` on a platform where the terminal cannot be waited on, and a writer there waits inside
    /// its own write instead.
    #[must_use]
    pub fn input_waiter(&self) -> Option<InputWaiter> {
        InputWaiter::of(self.master.as_ref())
    }

    /// Returns a handle that can be waited on until the application has written something.
    ///
    /// The terminal answers a read with nothing to read rather than waiting inside it, so the read
    /// loop waits here instead.
    #[must_use]
    #[cfg(unix)]
    pub fn output_waiter(&self) -> Option<OutputWaiter> {
        OutputWaiter::of(self.master.as_ref())
    }

    /// Returns a handle that can be waited on until the application has written something.
    ///
    /// It waits on the read the reader has already started, because a pipe has no readiness of its
    /// own to ask about.
    #[cfg(windows)]
    #[must_use]
    pub fn output_waiter(&self) -> Option<OutputWaiter> {
        self.output_event.try_clone().ok().map(OutputWaiter::over)
    }

    /// Returns the process group the terminal currently has in the foreground.
    ///
    /// This changes with every command an interactive shell runs, so it is read now rather than
    /// remembered from when the shell started.
    #[must_use]
    pub fn foreground_group(&self) -> Option<i32> {
        foreground_group(self.master.as_ref())
    }

    /// Sends the terminal's interrupt to the group it has in the foreground.
    ///
    /// The foreground group is the one the terminal itself would signal when the interrupt key is
    /// pressed, and for an interactive shell running a command that is the command's group, not
    /// the shell's. Signalling the shell's group instead would interrupt the shell and leave the
    /// command running, which is the opposite of what the key does.
    ///
    /// # Errors
    ///
    /// Returns an error when the terminal will not name a foreground group, so the caller can fall
    /// back to the group it does know.
    #[cfg(unix)]
    pub fn interrupt_foreground(&self) -> Result<()> {
        let group = self.foreground_group().ok_or_else(|| {
            WorkerError::pty(
                "interrupt the foreground application",
                "the terminal did not name a foreground process group",
            )
        })?;
        let pid = rustix::process::Pid::from_raw(group).ok_or_else(|| {
            WorkerError::pty(
                "interrupt the foreground application",
                "the foreground group is not a valid identifier",
            )
        })?;
        match rustix::process::kill_process_group(pid, rustix::process::Signal::INT) {
            Ok(()) => Ok(()),
            // The group is already gone, which is the outcome the caller wanted.
            Err(error) if error == rustix::io::Errno::SRCH => Ok(()),
            Err(error) => Err(WorkerError::pty(
                "interrupt the foreground application",
                error,
            )),
        }
    }

    /// Delivers the console's interrupt to the application attached to it.
    ///
    /// This platform has no foreground process group and no signal to send one. What it has is the
    /// console's own input: the byte a console turns into a control event for whatever is attached
    /// to it. It is written through the console rather than through the session's input, so an
    /// application that has stopped reading cannot hold it.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::Pty`] when the console will not take it.
    #[cfg(windows)]
    pub fn interrupt_foreground(&self) -> Result<()> {
        match self
            .console_input
            .write(&[crate::windows::conpty::INTERRUPT_BYTE])
        {
            Ok(1) => Ok(()),
            Ok(_) => Err(WorkerError::pty(
                "interrupt the foreground application",
                "the console is full, so it took none of the interrupt",
            )),
            Err(error) => Err(WorkerError::pty(
                "interrupt the foreground application",
                error,
            )),
        }
    }

    /// Sends the terminal's interrupt to the group it has in the foreground.
    ///
    /// # Errors
    ///
    /// Always returns an error: this platform names no foreground process group.
    #[cfg(not(any(unix, windows)))]
    pub fn interrupt_foreground(&self) -> Result<()> {
        Err(WorkerError::pty(
            "interrupt the foreground application",
            "this platform names no foreground process group",
        ))
    }

    /// Changes the terminal's geometry and notifies the foreground application.
    ///
    /// # Errors
    ///
    /// Returns a dimension failure when the geometry violates a constraint, and
    /// [`WorkerError::Pty`] when the kernel refuses the change.
    pub fn resize(&mut self, dimensions: Dimensions) -> Result<()> {
        dimensions.validate()?;
        self.master
            .resize(pty_size(dimensions))
            .map_err(|error| WorkerError::pty("resize the pseudo-terminal", error))?;
        self.dimensions = dimensions;
        Ok(())
    }
}

/// Ends a shell that was started and could not be recorded, and collects it, so that the launch
/// that refuses leaves no process behind.
///
/// The shell leads its session and its process group, and what it started in that group ends with
/// it. A job it put in a group of its own is outside this: where the session has a control group,
/// the caller ends the group; elsewhere nothing records the job, and it is the account's to stop.
/// The child has not been collected, so its number cannot have passed to another process and the
/// group is still its own.
fn end_unrecorded(child: &mut (dyn portable_pty::Child + Send + Sync)) {
    #[cfg(unix)]
    if let Some(group) = child
        .process_id()
        .and_then(|pid| i32::try_from(pid).ok())
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Holds the directory a start opened to the chain the host placed the session by. A start with no
/// chain to hold it to, and a directory that did not open (which fails the start with its own
/// words), are not compared. A chain that differs, a chain that is empty, and a chain that could
/// not be read all refuse the start; none of them reads a name instead.
///
/// Returns the chain that was read, to be reported as the one the shell started in.
#[cfg(unix)]
fn held_to_the_expected_chain(
    command: &ShellCommand,
    reads: &spawn::Reads,
) -> Result<Option<Vec<kr_transfer::ObjectIdentity>>> {
    let (Some(expected), Some(climbed)) = (&command.expected_start, reads.climbed()) else {
        return Ok(None);
    };
    match climbed {
        Ok(chain) if chain == expected => Ok(Some(chain.clone())),
        Ok(_) => Err(WorkerError::pty("start the root shell", directory::CHANGED)),
        Err(_) => Err(WorkerError::pty(
            "start the root shell",
            directory::UNREADABLE,
        )),
    }
}

/// The root shell running in a session's terminal.
pub struct RootShell {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    identity: ProcessStartIdentity,
    process_group: Option<i32>,
    /// The identities of the directory the shell started in and of every directory above it,
    /// nearest first, when the start was given a chain to compare and read one.
    start_chain: Option<Vec<kr_transfer::ObjectIdentity>>,
    /// Where each moment this shell is known to still hold its process number is left, when the
    /// session's record asked for them: the clock's reading before every call that can collect the
    /// shell's status and found it not collected before. See [`Self::leave_held_moments_in`].
    #[cfg(target_os = "linux")]
    held: Option<std::sync::Arc<std::sync::atomic::AtomicU64>>,
    /// Whether a call has found the shell's status collected, from which a later call proves
    /// nothing about when the number was held.
    #[cfg(target_os = "linux")]
    collected: bool,
    /// The console this shell runs in, which is where a request to stop is delivered.
    ///
    /// This platform has no signal that means "please stop". What it has is the console's own
    /// control byte, which is what the closure sequence's grace period is for: the shell is asked
    /// through the console, and force is the separate step that follows if it does not go.
    #[cfg(windows)]
    console_input: std::sync::Arc<crate::windows::conpty::Input>,
    /// The folder the shell was started in, held open from before the process was created until
    /// the shell has ended and its status is collected, when the start was given a chain to
    /// compare. It is released in the two calls that return the status, and not when this value
    /// is dropped: the session keeps this value after the shell has ended, and the folder would
    /// stay held for the life of the session.
    #[cfg(windows)]
    start_directory: Option<held_start::HeldStart>,
}

impl std::fmt::Debug for RootShell {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RootShell")
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

impl RootShell {
    /// Returns the identities of the directory the shell started in and of every directory above
    /// it, nearest first, when the start was given a chain to compare.
    #[must_use]
    pub fn start_chain(&self) -> Option<&[kr_transfer::ObjectIdentity]> {
        self.start_chain.as_deref()
    }

    /// Returns the shell's process and the kernel's record of when it started.
    #[must_use]
    pub const fn identity(&self) -> &ProcessStartIdentity {
        &self.identity
    }

    /// Returns the foreground process group of the terminal, where the platform reports one.
    #[must_use]
    pub const fn foreground_group(&self) -> Option<i32> {
        self.process_group
    }

    /// Returns the exit status if the shell has already ended.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::Pty`] when the status cannot be read.
    pub fn try_wait(&mut self) -> Result<Option<ShellExit>> {
        #[cfg(target_os = "linux")]
        let before = self.moment_before_a_wait();
        let status = self
            .child
            .try_wait()
            .map_err(|error| WorkerError::pty("read the root shell's status", error))?;
        #[cfg(target_os = "linux")]
        self.note_waited(before, status.is_some());
        #[cfg(windows)]
        if status.is_some() {
            self.start_directory = None;
        }
        Ok(status.map(exit_from))
    }

    /// Waits for the shell to end.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::Pty`] when the status cannot be read.
    pub fn wait(&mut self) -> Result<ShellExit> {
        #[cfg(target_os = "linux")]
        let before = self.moment_before_a_wait();
        let status = self
            .child
            .wait()
            .map_err(|error| WorkerError::pty("wait for the root shell", error))?;
        #[cfg(target_os = "linux")]
        self.note_waited(before, true);
        #[cfg(windows)]
        {
            self.start_directory = None;
        }
        Ok(exit_from(status))
    }

    /// Has the shell leave in `held` the latest moment it is known to hold its process number:
    /// the clock's reading, in milliseconds since the boot, taken before each call that can
    /// collect its status, for as long as no call has found it collected. The number is the
    /// shell's from its start until its status is collected, so a process that began before that
    /// moment began while the number named the shell's session. That is what lets a record tell
    /// the session it began from a new one on the same number once the shell has been collected.
    #[cfg(target_os = "linux")]
    pub fn leave_held_moments_in(&mut self, held: std::sync::Arc<std::sync::atomic::AtomicU64>) {
        self.held = Some(held);
    }

    #[cfg(target_os = "linux")]
    fn moment_before_a_wait(&self) -> Option<u64> {
        (self.held.is_some() && !self.collected).then(kr_ipc::clock::boot_elapsed_ms)
    }

    /// The call returned, collected or not: the shell held its number at `before` either way,
    /// when no earlier call had found it collected.
    #[cfg(target_os = "linux")]
    fn note_waited(&mut self, before: Option<u64>, collected: bool) {
        if let (Some(held), Some(moment)) = (&self.held, before) {
            held.fetch_max(moment, std::sync::atomic::Ordering::AcqRel);
        }
        self.collected |= collected;
    }

    /// Asks the shell and everything in its process group to stop.
    ///
    /// Signalling the group rather than the process is what reaches the children the shell
    /// started. The recorded start identity is checked first, so a recycled identifier belonging
    /// to an unrelated program is never signalled.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::Pty`] when the signal cannot be sent.
    pub fn request_stop(&mut self) -> Result<()> {
        self.signal_group(Signal::Terminate)
    }

    /// Ends the shell and its process group without waiting.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::Pty`] when the signal cannot be sent.
    pub fn force_stop(&mut self) -> Result<()> {
        self.signal_group(Signal::Kill)
    }

    /// Sends the terminal's interrupt to the root shell's own process group.
    ///
    /// This is the fallback. The interrupt normally goes to the terminal's *foreground* group,
    /// which [`Pty::interrupt_foreground`] reads from the terminal itself.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::Pty`] when the signal cannot be sent.
    pub fn interrupt(&mut self) -> Result<()> {
        self.signal_group(Signal::Interrupt)
    }

    #[cfg(unix)]
    fn signal_group(&mut self, signal: Signal) -> Result<()> {
        use kr_ipc::identity::{ProcessState, process_state};

        // A process identifier alone is never enough to justify a signal.
        match process_state(&self.identity) {
            ProcessState::Running => {}
            ProcessState::Ended => return Ok(()),
            ProcessState::Unknown { detail } => {
                return Err(WorkerError::pty("signal the root shell", detail));
            }
        }
        let raw = i32::try_from(self.identity.pid.get()).map_err(|_| {
            WorkerError::pty("signal the root shell", "the identifier is out of range")
        })?;
        let pid = rustix::process::Pid::from_raw(raw).ok_or_else(|| {
            WorkerError::pty("signal the root shell", "the identifier is not valid")
        })?;
        let result = match signal {
            Signal::Terminate => {
                rustix::process::kill_process_group(pid, rustix::process::Signal::TERM)
            }
            Signal::Kill => rustix::process::kill_process_group(pid, rustix::process::Signal::KILL),
            Signal::Interrupt => {
                rustix::process::kill_process_group(pid, rustix::process::Signal::INT)
            }
        };
        match result {
            Ok(()) => Ok(()),
            // The group is already gone, which is the outcome the caller wanted.
            Err(error) if error == rustix::io::Errno::SRCH => Ok(()),
            Err(error) => Err(WorkerError::pty("signal the root shell", error)),
        }
    }

    #[cfg(windows)]
    fn signal_group(&mut self, signal: Signal) -> Result<()> {
        match signal {
            // Asked, not ended. This platform has no signal that means "please stop", and the
            // closure sequence allows five seconds for one: turning the request into a forced
            // termination would spend that allowance before it began and would leave a shell
            // recorded as having stopped when it was asked. So the request is the console's own
            // control byte, delivered the same way an interrupt is, and force is the step after.
            Signal::Terminate | Signal::Interrupt => self.interrupt_through_console(),
            // Force. The session's job object is what reaches the descendants; this is the shell.
            Signal::Kill => self
                .child
                .kill()
                .map_err(|error| WorkerError::pty("signal the root shell", error)),
        }
    }

    /// Writes the console's control byte into the console this shell runs in.
    #[cfg(windows)]
    fn interrupt_through_console(&self) -> Result<()> {
        match self
            .console_input
            .write(&[crate::windows::conpty::INTERRUPT_BYTE])
        {
            Ok(1) => Ok(()),
            Ok(_) => Err(WorkerError::pty(
                "ask the root shell to stop",
                "the console took none of the request",
            )),
            Err(error) => Err(WorkerError::pty("ask the root shell to stop", error)),
        }
    }

    #[cfg(not(any(unix, windows)))]
    fn signal_group(&mut self, signal: Signal) -> Result<()> {
        match signal {
            Signal::Terminate | Signal::Kill => self
                .child
                .kill()
                .map_err(|error| WorkerError::pty("signal the root shell", error)),
            Signal::Interrupt => Err(WorkerError::pty(
                "interrupt the foreground application",
                "this platform names no foreground process group",
            )),
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Signal {
    Terminate,
    Kill,
    Interrupt,
}

fn exit_from(status: portable_pty::ExitStatus) -> ShellExit {
    ShellExit {
        code: status.exit_code(),
        signal: status.signal().map(ToOwned::to_owned),
    }
}

#[cfg(unix)]
fn foreground_group(master: &dyn MasterPty) -> Option<i32> {
    master.process_group_leader()
}

#[cfg(not(unix))]
const fn foreground_group(_master: &dyn MasterPty) -> Option<i32> {
    // Windows has no process groups on a console pseudo-terminal. Ownership there is the
    // per-session Job Object, which the Windows qualification pass installs.
    None
}

fn pty_size(dimensions: Dimensions) -> PtySize {
    PtySize {
        // Validation bounds columns at 2,048 and rows at 1,024, so both fit.
        rows: u16::try_from(dimensions.rows()).unwrap_or(u16::MAX),
        cols: u16::try_from(dimensions.columns()).unwrap_or(u16::MAX),
        pixel_width: 0,
        pixel_height: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A create that names a directory starts the shell in it and says the request named it; one
    /// that names none starts it in the platform's default root and says the worker chose it.
    #[test]
    fn a_start_names_the_directory_it_was_given_or_the_default_and_says_which() {
        use kr_protocol::session::WorkingDirectorySource;

        let (named, source) = start_directory(Some("a-folder")).expect("a named folder is taken");
        assert_eq!(named, "a-folder");
        assert_eq!(source, WorkingDirectorySource::CreateRequest);
        let (default, source) = start_directory(None).expect("the system names the default");
        assert_eq!(
            std::path::PathBuf::from(&default),
            kr_transfer::default_start_directory().expect("the system names the default"),
            "the default is the platform's root"
        );
        assert_eq!(source, WorkingDirectorySource::WorkerDefault);
    }

    /// A create that names no directory is refused when the system does not say what the default
    /// start is, in words that say a create that names a directory still works, and such a create
    /// is not asked of the system at all.
    #[test]
    fn a_create_naming_no_directory_is_refused_when_the_system_names_no_default() {
        use kr_protocol::session::WorkingDirectorySource;

        let _failing = kr_transfer::authority::testing::fail_the_default_start_query();
        let refusal = start_directory(None)
            .expect_err("a start with no named folder and no default is refused");
        let words = refusal.to_string();
        assert!(
            words.contains("when none is named"),
            "the refusal says what cannot be known: {words}"
        );
        assert!(
            words.contains("names a folder"),
            "the refusal says that a start that names a folder still works: {words}"
        );
        let (named, source) =
            start_directory(Some("a-folder")).expect("a named folder never asks the system");
        assert_eq!(named, "a-folder");
        assert_eq!(source, WorkingDirectorySource::CreateRequest);
    }

    /// KR-REQ-07.01: a terminal is created, at its size and with a reader, before any shell is
    /// launched into it; a shell can only be started inside a terminal that already exists.
    #[test]
    fn the_terminal_exists_before_any_shell_runs() {
        let pty = Pty::open(Dimensions::new(120, 40)).expect("opens");
        assert_eq!(pty.dimensions(), Dimensions::new(120, 40));
        // A reader exists before anything has been launched into it.
        pty.reader().expect("a reader");
    }

    /// A read of a terminal with nothing to read answers at once rather than waiting.
    ///
    /// The read loop counts each read under the lock a closing session measures what was read
    /// with, so a read that waited would hold that measure for as long as nothing arrived. The
    /// read runs on a thread of its own here, so a terminal that did wait fails this test rather
    /// than hanging it.
    #[cfg(unix)]
    #[test]
    fn a_read_with_nothing_to_read_answers_rather_than_waits() {
        let pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
        let mut reader = pty.reader().expect("a reader");
        let (answered, answer) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buffer = [0_u8; 64];
            let _ = answered.send(reader.read(&mut buffer).map_err(|error| error.kind()));
        });
        let result = answer
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the read answered rather than waited");
        assert_eq!(result, Err(std::io::ErrorKind::WouldBlock));
    }

    /// The copies of the terminal's master side that the waiters hold are not handed to a program
    /// started beside them: a program that held one would keep the terminal's other side open, and
    /// the session's end would not reach the writer waiting on it.
    #[cfg(unix)]
    #[test]
    fn a_program_started_beside_the_terminals_waiters_is_not_handed_their_descriptors() {
        let pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
        let input = pty.input_waiter().expect("a waiter for input");
        let output = pty.output_waiter().expect("a waiter for output");
        let held = kr_ipc::testing::descriptors_a_started_program_holds();
        for (what, handle) in [("input", &input.handle), ("output", &output.handle)] {
            let number = u32::try_from(std::os::fd::AsRawFd::as_raw_fd(handle)).expect("a number");
            assert!(
                !held.contains(&number),
                "a program started beside the {what} waiter holds its descriptor"
            );
        }
    }

    #[test]
    fn an_invalid_geometry_never_allocates_a_terminal() {
        assert!(matches!(
            Pty::open(Dimensions::new(2_048, 1_024)),
            Err(WorkerError::Dimensions(_))
        ));
    }

    /// Reads until `marker` appears, waiting on the terminal rather than inside the read.
    ///
    /// The terminal answers a read with nothing to read rather than waiting, which is what lets
    /// the worker steer its own loops; a test that reads from one waits the same way.
    fn read_until(pty: &Pty, reader: &mut Box<dyn Read + Send>, marker: &[u8]) -> Vec<u8> {
        let waiter = pty.output_waiter();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut seen = Vec::new();
        let mut buffer = [0_u8; 256];
        while std::time::Instant::now() < deadline {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    seen.extend_from_slice(&buffer[..read]);
                    if seen.windows(marker.len()).any(|window| window == marker) {
                        break;
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                    ) =>
                {
                    match waiter
                        .as_ref()
                        .map(|waiter| waiter.wait(std::time::Duration::from_millis(50)))
                    {
                        Some(Room::Gone) => break,
                        Some(_) => {}
                        None => std::thread::sleep(std::time::Duration::from_millis(50)),
                    }
                }
                Err(_) => break,
            }
        }
        seen
    }

    #[test]
    fn a_windows_command_line_can_be_taken_apart_again() {
        use std::ffi::OsString;

        // A path is mostly backslashes. The shell this host starts is named by one, so a line that
        // dropped them would start the wrong program or none at all.
        let plain = command_line(&[OsString::from(r"C:\Windows\System32\cmd.exe")]);
        assert_eq!(plain, r"C:\Windows\System32\cmd.exe");

        // A space makes it quoted, and the backslashes inside stay exactly as they are: they are
        // only special in front of a quotation mark.
        let spaced = command_line(&[OsString::from(r"C:\Program Files\PowerShell\pwsh.exe")]);
        assert_eq!(spaced, "\"C:\\Program Files\\PowerShell\\pwsh.exe\"");

        // A run of backslashes before a quotation mark is doubled, and one more is added for the
        // quotation mark itself.
        let embedded = command_line(&[OsString::from("say \\\\\"this\"")]);
        assert_eq!(embedded, "\"say \\\\\\\\\\\"this\\\"\"");

        // A run at the end is doubled, so the closing quote is not the one that was escaped.
        let trailing = command_line(&[OsString::from(r"c:\a b\")]);
        assert_eq!(trailing, "\"c:\\a b\\\\\"");

        // An empty argument is a pair of quotes rather than nothing at all.
        assert_eq!(command_line(&[OsString::from("")]), "\"\"");

        // And the arguments are separated by one space, in the order they were given.
        let several = command_line(&[
            OsString::from("/bin/sh"),
            OsString::from("-c"),
            OsString::from("echo hello"),
        ]);
        assert_eq!(several, "/bin/sh -c \"echo hello\"");
    }

    #[cfg(unix)]
    #[test]
    fn a_whole_second_is_expressed_as_a_wait_rather_than_a_refusal() {
        // A nanosecond field of a second or more is not a duration `poll` accepts: it is refused,
        // and a refusal reads as a terminal that has gone, which would stop a session's output for
        // good the first time its application paused.
        let whole = deadline(std::time::Duration::from_secs(1));
        assert_eq!((whole.tv_sec, whole.tv_nsec), (1, 0));
        let mixed = deadline(std::time::Duration::from_millis(1_020));
        assert_eq!((mixed.tv_sec, mixed.tv_nsec), (1, 20_000_000));
        let small = deadline(std::time::Duration::from_millis(20));
        assert_eq!((small.tv_sec, small.tv_nsec), (0, 20_000_000));
    }

    #[test]
    fn a_wait_of_a_whole_second_is_a_wait_rather_than_a_refusal() {
        // A terminal with nothing to read has nothing to read, and has not gone.
        let pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
        let waiter = pty.output_waiter().expect("a waiter");
        let started = std::time::Instant::now();
        assert_eq!(waiter.wait(std::time::Duration::from_secs(1)), Room::NotYet);
        assert!(
            started.elapsed() >= std::time::Duration::from_millis(500),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_shell_runs_in_the_terminal_and_its_output_is_read_back() {
        let mut pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
        let mut reader = pty.reader().expect("a reader");
        let mut shell = pty
            .launch(&crate::testing::posix_script("printf hello"), |_| Ok(()))
            .expect("launches");
        assert!(shell.identity().pid.get() > 0);
        let seen = read_until(&pty, &mut reader, b"hello");
        assert!(
            seen.windows(5).any(|window| window == b"hello"),
            "the shell's output reached the reader"
        );
        let exit = shell.wait().expect("waits");
        assert_eq!(exit.code, 0);
    }

    /// A shell the worker starts does not inherit the signals the worker's own process ignores: a
    /// process started with hangup, interrupt and quit ignored (as a background job of a
    /// non-interactive shell is) gives its shell the default dispositions.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_shell_does_not_inherit_the_signals_the_worker_ignores() {
        const HANGUP_INTERRUPT_QUIT: u64 = 0b111;
        const INSIDE: &str = "KR_PTY_SIGNAL_CASE_INSIDE";
        const NAME: &str = "pty::tests::a_shell_does_not_inherit_the_signals_the_worker_ignores";
        fn ignored(line: &str) -> u64 {
            u64::from_str_radix(line.trim().trim_start_matches("SigIgn:").trim(), 16)
                .expect("the ignored signals are a hexadecimal mask")
        }
        if std::env::var_os(INSIDE).is_none() {
            let status = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(format!(
                    "trap '' HUP INT QUIT; exec \"$0\" --exact {NAME} --nocapture"
                ))
                .arg(std::env::current_exe().expect("this test's executable"))
                .env(INSIDE, "1")
                .status()
                .expect("the test starts again with those signals ignored");
            assert!(status.success(), "the case inside ended with {status}");
            return;
        }
        let own = std::fs::read_to_string("/proc/self/status").expect("this process's status");
        let own = own
            .lines()
            .find(|line| line.starts_with("SigIgn:"))
            .expect("the status names the ignored signals");
        assert_eq!(
            ignored(own) & HANGUP_INTERRUPT_QUIT,
            HANGUP_INTERRUPT_QUIT,
            "the test process ignores hangup, interrupt and quit before the shell starts"
        );
        let mut pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
        let mut reader = pty.reader().expect("a reader");
        let mut shell = pty
            .launch(
                &crate::testing::posix_script(
                    "while IFS= read -r line; do case $line in SigIgn:*) printf '%s\\n' \"$line\" ;; esac; \
                     done < /proc/$$/status; printf ENDED",
                ),
                |_| Ok(()),
            )
            .expect("launches");
        let seen = String::from_utf8_lossy(&read_until(&pty, &mut reader, b"ENDED")).into_owned();
        shell.wait().expect("waits");
        let line = seen
            .lines()
            .find(|line| line.contains("SigIgn:"))
            .expect("the shell reported its ignored signals");
        assert_eq!(
            ignored(line) & HANGUP_INTERRUPT_QUIT,
            0,
            "the shell the worker started ignores none of hangup, interrupt and quit: {line}"
        );
    }

    #[test]
    fn the_environment_is_replaced_rather_than_inherited() {
        // The worker's own process has this set and the launch environment does not carry it, so
        // a shell that sees it would be inheriting rather than being given its environment.
        // Not one of the variables the test shell is deliberately given: those are what a program
        // on this platform needs to start at all, and seeing one would prove nothing.
        let inherited = if cfg!(windows) {
            "COMPUTERNAME"
        } else {
            "HOME"
        };
        assert!(
            std::env::var_os(inherited).is_some(),
            "the test process has {inherited}"
        );
        let mut pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
        let mut reader = pty.reader().expect("a reader");
        let mut shell = pty
            .launch(
                &crate::testing::posix_script(&format!("printf %s \"[${{{inherited}:-absent}}]\"")),
                |_| Ok(()),
            )
            .expect("launches");
        let seen = read_until(&pty, &mut reader, b"[absent]");
        shell.wait().expect("waits");
        assert!(
            seen.windows(8).any(|window| window == b"[absent]"),
            "the worker's own environment did not reach the shell"
        );
    }

    #[test]
    fn a_second_shell_cannot_be_started_in_the_same_terminal() {
        let mut pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
        let mut first = pty
            .launch(&crate::testing::posix_script("exit 0"), |_| Ok(()))
            .expect("launches");
        first.wait().expect("waits");
        assert!(matches!(
            pty.launch(&crate::testing::posix_script("exit 0"), |_| Ok(())),
            Err(WorkerError::Pty { .. })
        ));
    }

    /// A shell that was started and whose identity cannot be read is ended and collected before the
    /// launch refuses: the refusal leaves no process running and none waiting to be collected.
    ///
    /// A shell that is not collected holds its number, even as a zombie, so the case asks whether
    /// the number still names the shell it started, which says nothing about another process that
    /// has the number now and takes no status from one. A shell that is left is ended and
    /// collected by the case itself, so that a failure leaves nothing behind.
    #[cfg(unix)]
    #[test]
    fn a_shell_whose_identity_cannot_be_read_is_ended_and_collected_before_the_launch_refuses() {
        use rustix::process::{Pid, Signal, WaitOptions, kill_process, waitpid};

        let mut pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
        let mut started = None;
        let refused = pty.launch_reading(
            &crate::testing::posix_script("sleep 600"),
            |_| Ok(()),
            |pid| {
                started = Some((pid, kr_ipc::identity::started_process_identity(pid).ok()));
                Err(kr_ipc::IpcError::IdentityUnavailable {
                    what: "process start identity",
                    detail: "the case would not say".to_owned(),
                })
            },
        );
        let (number, shell) = started.expect("the shell was started");
        let left = shell.is_some_and(|shell| {
            kr_ipc::identity::process_start_identity(number).is_ok_and(|now| now == shell)
        });
        if left {
            // The number still names the shell, which nothing has collected, so it is still the
            // test's child and the number is not another process's.
            let pid = i32::try_from(number)
                .ok()
                .and_then(Pid::from_raw)
                .expect("a process number");
            let _ = kill_process(pid, Signal::KILL);
            let _ = waitpid(Some(pid), WaitOptions::empty());
        }
        assert!(
            matches!(refused, Err(WorkerError::Ipc(_))),
            "the refusal says why: {refused:?}"
        );
        assert!(
            !left,
            "the shell was still there, running or waiting to be collected, when the launch refused"
        );
    }

    /// KR-REQ-19.04 and KR-REQ-25.14: a start the admission refuses has created no process and
    /// has not used the terminal: the shell is started in it afterwards.
    #[test]
    fn a_start_the_admission_refuses_leaves_the_terminal_unused() {
        let mut pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
        let refused = pty.launch(&crate::testing::posix_script("exit 0"), |_| {
            Err(WorkerError::PermissionDenied {
                detail: "the moment has passed".to_owned(),
            })
        });
        assert!(matches!(refused, Err(WorkerError::PermissionDenied { .. })));
        let mut shell = pty
            .launch(&crate::testing::posix_script("exit 0"), |_| Ok(()))
            .expect("the terminal was not used by the refused start");
        assert_eq!(shell.wait().expect("waits").code, 0);
    }

    /// KR-REQ-19.04 and KR-REQ-25.14: on Windows the system reads the directory and looks for the
    /// program as it creates the process, after the admission has allowed the start, and a read
    /// that waits can carry the start past its moment. So the admission is asked again once the
    /// process exists, before it runs: a start whose moment has passed by then ends the process
    /// unstarted and fails with the admission's own refusal.
    ///
    /// The moment passes here as the process is created: the admission allows the start while no
    /// process exists and refuses it once one does, which is only so if it is asked after the
    /// creation. The process is ended without having run, and nothing it would have done is done.
    #[cfg(windows)]
    #[test]
    fn a_start_whose_moment_passes_as_the_process_is_created_runs_nothing() {
        use crate::windows::conpty::{CREATED, OutputWaiter, RESUMED};

        let host = kr_ipc::testing::TempHost::create();
        let work = host.root().join("work");
        std::fs::create_dir(&work).expect("the directory the shell is to start in");
        let mut command = crate::testing::posix_script(": > ran-here");
        command.cwd = work.display().to_string();
        let mut pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
        CREATED.with(|created| created.borrow_mut().take());
        RESUMED.with(|resumed| resumed.set(false));
        // Whether the process was there, to be described by the kernel, and had not been resumed,
        // when the start was refused.
        let existed = std::cell::Cell::new(false);
        let not_yet_running = std::cell::Cell::new(false);
        let refused = pty.launch(&command, |_| {
            match CREATED.with(|created| created.borrow().as_ref().map(|(process, _)| *process)) {
                None => Ok(()),
                Some(process) => {
                    existed.set(kr_ipc::identity::process_start_identity(process).is_ok());
                    not_yet_running.set(!RESUMED.with(std::cell::Cell::get));
                    Err(WorkerError::PermissionDenied {
                        detail: "the moment has passed".to_owned(),
                    })
                }
            }
        });
        let outcome = match &refused {
            Ok(_) => "a shell was started".to_owned(),
            Err(error) => error.to_string(),
        };
        assert!(
            matches!(refused, Err(WorkerError::PermissionDenied { .. })),
            "the start is refused with the admission's refusal: {outcome}"
        );
        assert!(
            existed.get(),
            "the process existed when the start was refused"
        );
        assert!(
            not_yet_running.get(),
            "the process had not been resumed when the start was refused"
        );
        // The process goes: ended by the refused start. A process handle is signalled when the
        // process ends, so this waits on that and not on a clock; the minute only ends a case
        // whose process is still there.
        let (_, process) = CREATED
            .with(|created| created.borrow_mut().take())
            .expect("the start created a process");
        assert_eq!(
            OutputWaiter::over(process).wait(std::time::Duration::from_secs(60)),
            Room::Ready,
            "the process a refused start created is still there"
        );
        assert!(
            !work.join("ran-here").exists(),
            "the shell ran, though its start was refused"
        );
        assert!(pty.was_used(), "the terminal was handed to the start");
    }

    /// KR-REQ-19.04 and KR-REQ-25.14: once the admission has allowed the start, the directory is
    /// not read again. The directory is moved away inside the admission, as a mount or an owner
    /// could take it, and the shell still starts in the directory that was opened before: reading
    /// the name again would find nothing there and fail the start.
    #[cfg(unix)]
    #[test]
    fn the_directory_is_not_read_again_once_the_start_is_admitted() {
        let host = kr_ipc::testing::TempHost::create();
        let (work, moved, home) = (
            host.root().join("work"),
            host.root().join("moved"),
            host.root().join("home"),
        );
        std::fs::create_dir(&work).expect("the directory the shell is to start in");
        std::fs::create_dir(&home).expect("the home directory");
        let mut command = crate::testing::posix_script(": > ran-here");
        command.cwd = work.display().to_string();
        command
            .environment
            .push(("HOME".to_owned(), home.display().to_string()));
        let mut pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
        let mut shell = pty
            .launch(&command, |named_is_there| {
                assert!(named_is_there, "the directory is there when it is asked");
                std::fs::rename(&work, &moved).expect("the directory goes");
                Ok(())
            })
            .expect("launches");
        shell.wait().expect("the shell ends");
        assert!(
            moved.join("ran-here").exists(),
            "the shell started in the directory that was opened; the home directory holds {:?}",
            std::fs::read_dir(&home).map(|entries| entries
                .flatten()
                .map(|entry| entry.file_name())
                .collect::<Vec<_>>())
        );
    }

    /// Makes the record of what this thread creates, in `root`, and the runtime it is found by. A
    /// start that was refused before a process was made wrote no line to it, which a look at what
    /// a process would have left cannot show: a process made a moment before has not written yet.
    fn record_creations_in(root: &std::path::Path) -> tokio::runtime::Runtime {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime to find the record by");
        {
            let _entered = runtime.enter();
            kr_ipc::testing::created::begin(root).expect("the record is made");
        }
        runtime
    }

    /// The lines the record in `root` holds, which are the creations a start tried.
    fn creations_in(root: &std::path::Path) -> Vec<kr_ipc::testing::created::Created> {
        kr_ipc::testing::created::read(root).expect("the record can be read")
    }

    /// KR-REQ-14.32: a directory that is not there is told to the admission, and when the
    /// admission allows the start it still fails, with words that say what is wrong with the
    /// directory, the same words on every platform: the root shell's process is not created, so
    /// the shell is not started in the account's home directory or in the directory in front of a
    /// NUL character instead, whether the name is missing, is a file, lies under one or holds a
    /// NUL character.
    #[test]
    fn a_directory_that_does_not_open_is_told_to_the_admission_and_the_start_fails() {
        let host = kr_ipc::testing::TempHost::create();
        let runtime = record_creations_in(host.root());
        let _entered = runtime.enter();
        let home = host.root().join("home");
        std::fs::create_dir(&home).expect("the home directory");
        let file = host.root().join("a-file");
        std::fs::write(&file, b"a file\n").expect("a file");
        // Below a file, Windows answers that the name is not there, so that entry is Unix's.
        let below_a_file = (
            "a name under a file",
            file.join("inside").display().to_string(),
            "is not a directory",
        );
        let named = [
            (
                "a missing name",
                host.root().join("not-there").display().to_string(),
                "is not there",
            ),
            ("a file", file.display().to_string(), "is not a directory"),
            (
                "a NUL after a directory that is there",
                format!("{}\0not-there", home.display()),
                "its name holds a NUL character",
            ),
        ]
        .into_iter()
        .chain(cfg!(unix).then_some(below_a_file));
        for (what, cwd, words) in named {
            let mut command = crate::testing::posix_script(": > ran-here");
            command.cwd = cwd;
            command
                .environment
                .push(("HOME".to_owned(), home.display().to_string()));
            let mut pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
            let told = std::cell::Cell::new(None);
            let outcome = pty.launch(&command, |named_is_there| {
                told.set(Some(named_is_there));
                Ok(())
            });
            assert_eq!(told.get(), Some(false), "{what}");
            let Err(refused @ WorkerError::Pty { .. }) = outcome else {
                panic!("{what}: the start fails: {outcome:?}");
            };
            assert!(refused.to_string().contains(words), "{what}: {refused}");
            let created = creations_in(host.root());
            assert!(
                created.is_empty(),
                "{what}: no process was to be created: {created:?}"
            );
        }
    }

    /// What a refused start says when the folder it was to start in is not the one it was given.
    #[cfg(unix)]
    const CHANGED: &str = "the place the session was to start in changed while the session started";

    /// What a refused start says when the folders above its own could not be read.
    #[cfg(unix)]
    const UNREADABLE: &str =
        "the place the session was to start in could not be read while the session started";

    /// The identities of `directory` and of every folder above it, nearest first, as the start
    /// reads them.
    #[cfg(unix)]
    fn chain_of(directory: &std::path::Path) -> Vec<kr_transfer::ObjectIdentity> {
        let held = kr_transfer::open_start_directory(directory).expect("the folder opens");
        let copy = kr_transfer::dir_from_descriptor(&held).expect("a copy of the descriptor");
        kr_transfer::identity_chain_from(copy)
            .expect("the chain is read")
            .identities()
            .to_vec()
    }

    /// The identities of `directory` and of every folder above it, nearest first, read by the names
    /// alone: `stat` of each of its ancestors.
    #[cfg(unix)]
    fn chain_by_name(directory: &std::path::Path) -> Vec<kr_transfer::ObjectIdentity> {
        use std::os::unix::fs::MetadataExt as _;

        std::fs::canonicalize(directory)
            .expect("the folder resolves")
            .ancestors()
            .map(|path| {
                let found = std::fs::metadata(path).expect("a folder on the way up");
                kr_transfer::ObjectIdentity {
                    device: found.dev(),
                    file_id: found.ino(),
                }
            })
            .collect()
    }

    /// Launches `command` in a terminal of its own, and says how many times the admission was
    /// asked. The terminal is returned with the result: a shell started in it ends when it goes.
    #[cfg(unix)]
    fn launch_counting(command: &ShellCommand) -> (Result<RootShell>, usize, Pty) {
        let mut pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
        let asked = std::cell::Cell::new(0_usize);
        let outcome = pty.launch(command, |_| {
            asked.set(asked.get() + 1);
            Ok(())
        });
        (outcome, asked.get(), pty)
    }

    /// Gives a folder its usual mode back when dropped, so that the folder it is in can be removed.
    #[cfg(unix)]
    struct Searchable(std::path::PathBuf);

    #[cfg(unix)]
    impl Drop for Searchable {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt as _;

            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
    }

    /// Takes the right to search a folder away and says whether that kept this account out of it:
    /// a refusal for want of the right is `true`, a probe that gets through is `false`, and any
    /// other error is a panic that names it, since it is not evidence of a missing right. The mode
    /// is given back at once.
    #[cfg(unix)]
    fn mode_keeps_this_account_out(folder: &std::path::Path, inside: &str) -> bool {
        use std::os::unix::fs::PermissionsExt as _;

        let _restored = Searchable(folder.to_path_buf());
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o000))
            .expect("takes the right away");
        match std::fs::metadata(folder.join(inside)) {
            Ok(_) => false,
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => true,
            Err(error) => panic!("the probe failed for a reason that is not the right: {error}"),
        }
    }

    /// Waits for the shell to end for ten seconds at most and says whether it did, so that a shell
    /// that does not end is a failed assertion of the case that waits and not a case that stands
    /// for as long as the row driver allows. The terminal is read as the wait goes on: on macOS a
    /// shell that cannot name its folder says so on the terminal, and does not end while that line
    /// is unread. The read does not hold the loop: the terminal answers a read with nothing to read
    /// rather than waiting (`answer_rather_than_wait`), and the case below holds that, since it
    /// asks the helper to wait for a silent shell that does not end.
    #[cfg(unix)]
    fn ended_within_ten_seconds(shell: &mut RootShell, pty: &Pty) -> bool {
        let mut reader = pty.reader().expect("the terminal is read");
        let mut unread = [0_u8; 256];
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let _ = reader.read(&mut unread);
            if shell
                .try_wait()
                .expect("the shell's status is read")
                .is_some()
            {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        false
    }

    /// The bound of the wait stands: a shell that sleeps past it and writes nothing is answered
    /// with `false` at the bound, and not waited for. The shell is then ended by force, and the
    /// helper says it ended, so that nothing of it stays.
    #[cfg(unix)]
    #[test]
    fn a_wait_for_a_silent_shell_that_does_not_end_gives_up_at_its_bound() {
        let mut pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
        let mut shell = pty
            .launch(&crate::testing::posix_script("sleep 30"), |_| Ok(()))
            .expect("launches");
        let started = std::time::Instant::now();
        let ended = ended_within_ten_seconds(&mut shell, &pty);
        let waited = started.elapsed();
        shell.force_stop().expect("forces");
        let gone = ended_within_ten_seconds(&mut shell, &pty);
        assert!(
            !ended,
            "a shell that sleeps for thirty seconds has not ended"
        );
        assert!(
            waited >= std::time::Duration::from_secs(9)
                && waited < std::time::Duration::from_secs(15),
            "the wait ended at its bound: {waited:?}"
        );
        assert!(gone, "the shell that was ended by force is gone");
    }

    /// KR-REQ-14.32: a start whose folder and the folders above it are not the ones the start was
    /// given is refused before the admission is asked and before the root shell or any process of
    /// the session exists: another folder, the same number on another device, another number on
    /// the same device, a different first or last folder above, the folders above in another
    /// order, a longer chain, a shorter one and an empty one.
    #[cfg(unix)]
    #[test]
    fn a_start_in_another_place_than_the_one_expected_is_refused_before_the_root_shell_exists() {
        let host = kr_ipc::testing::TempHost::create();
        let runtime = record_creations_in(host.root());
        let _entered = runtime.enter();
        let (work, other) = (host.root().join("work"), host.root().join("other"));
        std::fs::create_dir(&work).expect("the folder the shell is to start in");
        std::fs::create_dir(&other).expect("another folder");
        let expected = chain_of(&work);
        assert!(
            expected.len() >= 4,
            "the start, folders above it and the top"
        );
        let last = expected.len() - 1;
        let bumped = |at: usize, device: bool| {
            let mut chain = expected.clone();
            if device {
                chain[at].device = chain[at].device.wrapping_add(1);
            } else {
                chain[at].file_id = chain[at].file_id.wrapping_add(1);
            }
            chain
        };
        let mut reordered = expected.clone();
        reordered.swap(1, 2);
        let mut longer = expected.clone();
        longer.push(expected[0]);
        let mut shorter = expected.clone();
        shorter.pop();
        let mut repeated = expected.clone();
        repeated.insert(1, expected[1]);
        let variants = [
            ("another folder", chain_of(&other)),
            ("the same number on another device", bumped(0, true)),
            ("another number on the same device", bumped(0, false)),
            ("a different first folder above", bumped(1, false)),
            ("a different last folder above", bumped(last, false)),
            ("the folders above in another order", reordered),
            ("a longer chain", longer),
            ("a shorter chain", shorter),
            ("the same folders with one of them repeated", repeated),
            ("an empty chain", Vec::new()),
        ];
        for (what, chain) in variants {
            let mut command = crate::testing::posix_script(": > ran-here");
            command.cwd = work.display().to_string();
            command.expected_start = Some(chain);
            let (outcome, asked, pty) = launch_counting(&command);
            let Err(refused @ WorkerError::Pty { .. }) = outcome else {
                panic!("{what}: the start is refused: {outcome:?}");
            };
            assert!(refused.to_string().contains(CHANGED), "{what}: {refused}");
            assert_eq!(asked, 0, "{what}: the admission was not asked");
            let created = creations_in(host.root());
            assert!(
                created.is_empty(),
                "{what}: no process was to be created: {created:?}"
            );
            assert!(!work.join("ran-here").exists(), "{what}: the shell ran");
            assert!(pty.slave.is_some(), "{what}: the terminal was not used");
        }
    }

    /// KR-REQ-14.32: a start in the folder it was given, with the folders above it as it was
    /// given them, starts, and the admission is asked once.
    #[cfg(unix)]
    #[test]
    fn a_start_in_the_place_that_was_expected_starts() {
        let host = kr_ipc::testing::TempHost::create();
        let work = host.root().join("work");
        std::fs::create_dir(&work).expect("the folder the shell is to start in");
        let mut command = crate::testing::posix_script(": > ran-here");
        command.cwd = work.display().to_string();
        command.expected_start = Some(chain_of(&work));
        let expected = chain_of(&work);
        let (outcome, asked, pty) = launch_counting(&command);
        let Ok(mut shell) = outcome else {
            panic!("a start in the place that was expected starts: {outcome:?}");
        };
        assert_eq!(asked, 1, "the admission was asked once");
        assert_eq!(
            shell.start_chain(),
            Some(expected.as_slice()),
            "the shell reports the chain it started in"
        );
        assert!(
            ended_within_ten_seconds(&mut shell, &pty),
            "the shell did not end within ten seconds"
        );
        assert!(
            work.join("ran-here").exists(),
            "the shell ran in the folder"
        );
    }

    /// KR-REQ-14.32: the chain a start is held to is read from the folder that was opened and not
    /// from its name: at the moment of the race the folder is moved away and another folder is put
    /// at its name, and the start still goes ahead in the folder that was opened, with that
    /// folder's chain.
    #[cfg(unix)]
    #[test]
    fn a_start_is_read_from_the_folder_that_was_opened_and_not_from_its_name() {
        let host = kr_ipc::testing::TempHost::create();
        let (work, moved) = (host.root().join("work"), host.root().join("moved"));
        std::fs::create_dir(&work).expect("the folder the shell is to start in");
        let expected = chain_of(&work);
        let (named, taken_away) = (work.clone(), moved.clone());
        spawn::between_the_open_and_the_climb(move |_| {
            std::fs::rename(&named, &taken_away).expect("the folder goes");
            std::fs::create_dir(&named).expect("another folder takes its name");
        });
        let mut command = crate::testing::posix_script(": > ran-here");
        command.cwd = work.display().to_string();
        command.expected_start = Some(expected.clone());
        let (outcome, asked, pty) = launch_counting(&command);
        let Ok(mut shell) = outcome else {
            panic!("the start goes ahead in the folder that was opened: {outcome:?}");
        };
        assert_eq!(asked, 1, "the admission was asked once");
        assert_eq!(
            shell.start_chain(),
            Some(expected.as_slice()),
            "the chain read is the one of the folder that was opened"
        );
        assert!(
            ended_within_ten_seconds(&mut shell, &pty),
            "the shell did not end within ten seconds"
        );
        assert!(
            moved.join("ran-here").exists(),
            "the shell ran in the folder that was opened"
        );
        assert!(
            !work.join("ran-here").exists(),
            "and not in the folder that took its name"
        );
    }

    /// KR-REQ-14.32: a folder that does not open is not compared: the chain the start was given
    /// is ignored, the admission is told the folder is not there and the start fails with the words
    /// of the open, as it does when no chain was given.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_does_not_open_is_not_compared() {
        let host = kr_ipc::testing::TempHost::create();
        let runtime = record_creations_in(host.root());
        let _entered = runtime.enter();
        let mut command = crate::testing::posix_script(": > ran-here");
        command.cwd = host.root().join("not-there").display().to_string();
        command.expected_start = Some(chain_of(host.root()));
        let mut pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
        let told = std::cell::Cell::new(None);
        let outcome = pty.launch(&command, |named_is_there| {
            told.set(Some(named_is_there));
            Ok(())
        });
        assert_eq!(
            told.get(),
            Some(false),
            "the admission is told it is not there"
        );
        let Err(refused @ WorkerError::Pty { .. }) = outcome else {
            panic!("the start fails: {outcome:?}");
        };
        let words = refused.to_string();
        assert!(words.contains("is not there"), "{words}");
        assert!(
            !words.contains(CHANGED) && !words.contains(UNREADABLE),
            "{words}"
        );
        assert!(
            creations_in(host.root()).is_empty(),
            "no process was to be created"
        );
    }

    /// KR-REQ-14.32: a start whose climb cannot read a step above its folder is refused before the
    /// admission is asked and before the root shell or any process of the session exists. The real
    /// condition: a folder above the start's parent loses the right to be searched after the
    /// start's folder was opened, in the moment a real race would change it. Where the probe gets
    /// through, a mode stops nothing, and the case then stands down and says so.
    #[cfg(unix)]
    #[test]
    fn a_start_whose_climb_cannot_read_a_step_because_a_folder_may_not_be_searched_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;

        let host = kr_ipc::testing::TempHost::create();
        let runtime = record_creations_in(host.root());
        let _entered = runtime.enter();
        let above = host.root().join("a");
        let work = above.join("b").join("work");
        std::fs::create_dir_all(&work).expect("the folder the shell is to start in");
        let expected = chain_of(&work);
        if !mode_keeps_this_account_out(&above, "b") {
            kr_ipc::testing::stand_down(
                "NOT RUN: the probe got through, so the account's rights do not bind here: the \
                 assertions that a start is refused when a folder above it may not be searched \
                 did not run",
            );
            return;
        }
        let _restored = Searchable(above.clone());
        let locked = above.clone();
        spawn::between_the_open_and_the_climb(move |_| {
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))
                .expect("takes the right away at the moment of the race");
        });
        let mut command = crate::testing::posix_script(": > ran-here");
        command.cwd = work.display().to_string();
        command.expected_start = Some(expected);
        let (outcome, asked, pty) = launch_counting(&command);
        let Err(refused @ WorkerError::Pty { .. }) = outcome else {
            panic!("a folder above that may not be searched: the start is refused: {outcome:?}");
        };
        assert!(refused.to_string().contains(UNREADABLE), "{refused}");
        assert_eq!(asked, 0, "the admission was not asked");
        let created = creations_in(host.root());
        assert!(
            created.is_empty(),
            "no process was to be created: {created:?}"
        );
        assert!(!work.join("ran-here").exists(), "the shell ran");
        assert!(pty.slave.is_some(), "the terminal was not used");
    }

    /// KR-REQ-14.32: the same refusal when a step is made to fail with every permission as it was,
    /// the names still giving the chain the start was given: no name is tried instead.
    #[cfg(unix)]
    #[test]
    fn a_start_whose_climb_cannot_read_a_step_that_a_name_would_give_is_refused() {
        let host = kr_ipc::testing::TempHost::create();
        let runtime = record_creations_in(host.root());
        let _entered = runtime.enter();
        let work = host.root().join("work");
        std::fs::create_dir(&work).expect("the folder the shell is to start in");
        // The canonical path, so that the names and the descriptor read the same folders even when
        // the temporary folder lies below a link.
        let work = std::fs::canonicalize(&work).expect("the folder has a canonical path");
        let expected = chain_of(&work);
        assert_eq!(
            chain_by_name(&work),
            expected,
            "the names give the chain the start was given"
        );
        let _failing = kr_transfer::authority::testing::fail_a_climb_step(expected[0], 1);
        let mut command = crate::testing::posix_script(": > ran-here");
        command.cwd = work.display().to_string();
        command.expected_start = Some(expected);
        let (outcome, asked, pty) = launch_counting(&command);
        let Err(refused @ WorkerError::Pty { .. }) = outcome else {
            panic!("a step made to fail: the start is refused: {outcome:?}");
        };
        assert!(refused.to_string().contains(UNREADABLE), "{refused}");
        assert_eq!(asked, 0, "the admission was not asked");
        let created = creations_in(host.root());
        assert!(
            created.is_empty(),
            "no process was to be created: {created:?}"
        );
        assert!(!work.join("ran-here").exists(), "the shell ran");
        assert!(pty.slave.is_some(), "the terminal was not used");
    }

    /// KR-REQ-14.32: a start given no chain to compare reads no folder above its own: a folder
    /// above its parent that has lost the right to be searched does not refuse it, no step of a
    /// climb is made, and the shell reports no chain. Where the probe gets through, a mode stops
    /// nothing: the case says so for the folder that loses its right and asserts the rest all the
    /// same, since the count of steps and the chain hold on every host.
    #[cfg(unix)]
    #[test]
    fn a_start_with_no_expectation_reads_no_ancestor() {
        use std::os::unix::fs::PermissionsExt as _;

        let host = kr_ipc::testing::TempHost::create();
        let above = host.root().join("a");
        let work = above.join("b").join("work");
        std::fs::create_dir_all(&work).expect("the folder the shell is to start in");
        let kept_out = mode_keeps_this_account_out(&above, "b");
        if !kept_out {
            kr_ipc::testing::stand_down(
                "NOT RUN: the probe got through, so the account's rights do not bind here: the \
                 part that takes the search right away at the moment of the race did not run; the \
                 start, the count of climb steps and the chain are asserted all the same",
            );
        }
        let first = chain_of(&work)[0];
        let made = kr_transfer::authority::testing::climb_steps_made(first);
        let _restored = Searchable(above.clone());
        if kept_out {
            let locked = above.clone();
            spawn::between_the_open_and_the_climb(move |_| {
                std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))
                    .expect("takes the right away at the moment of the race");
            });
        }
        let mut command = crate::testing::posix_script(": > ran-here");
        command.cwd = work.display().to_string();
        assert_eq!(command.expected_start, None);
        let (outcome, asked, pty) = launch_counting(&command);
        let mut shell = outcome.expect("a start with nothing to compare starts");
        assert_eq!(asked, 1);
        assert_eq!(
            kr_transfer::authority::testing::climb_steps_made(first) - made,
            0,
            "no step of a climb was made"
        );
        assert_eq!(shell.start_chain(), None, "and no chain was read");
        assert!(
            ended_within_ten_seconds(&mut shell, &pty),
            "the shell did not end within ten seconds"
        );
    }

    /// A program that cannot be run is a start that failed: it is reported when the start is
    /// asked for, and not as a shell that began and ended. One that is not there and one that is
    /// there and may not be run are both refused.
    #[cfg(unix)]
    #[test]
    fn a_program_that_cannot_be_run_fails_the_start() {
        use std::os::unix::fs::PermissionsExt as _;

        let host = kr_ipc::testing::TempHost::create();
        let not_executable = host.root().join("not-executable");
        std::fs::write(&not_executable, b"#!/bin/sh\nexit 0\n").expect("a file");
        std::fs::set_permissions(&not_executable, std::fs::Permissions::from_mode(0o600))
            .expect("that may not be run");
        for program in [host.root().join("not-there"), not_executable] {
            let mut command = crate::testing::posix_script("exit 0");
            command.program = program.display().to_string();
            let mut pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
            let outcome = pty.launch(&command, |_| Ok(()));
            assert!(
                matches!(outcome, Err(WorkerError::Pty { .. })),
                "{program:?} was started: {outcome:?}"
            );
        }
    }

    /// A directory that can be entered and not listed is one a shell starts in: entering it needs
    /// the right to search it and not the right to read it.
    #[cfg(unix)]
    #[test]
    fn a_directory_that_can_be_entered_and_not_listed_is_where_the_shell_starts() {
        use std::os::unix::fs::PermissionsExt as _;

        let host = kr_ipc::testing::TempHost::create();
        let (work, home) = (host.root().join("work"), host.root().join("home"));
        std::fs::create_dir(&work).expect("the directory the shell is to start in");
        std::fs::create_dir(&home).expect("the home directory");
        std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o300))
            .expect("that can be entered and not listed");
        let mut command = crate::testing::posix_script(": > ran-here");
        command.cwd = work.display().to_string();
        command
            .environment
            .push(("HOME".to_owned(), home.display().to_string()));
        let mut pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
        let told = std::cell::Cell::new(None);
        let started = pty.launch(&command, |named_is_there| {
            told.set(Some(named_is_there));
            Ok(())
        });
        let mut shell = started.expect("launches");
        shell.wait().expect("the shell ends");
        std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o700))
            .expect("it can be read again");
        assert_eq!(told.get(), Some(true), "the directory is there");
        assert!(work.join("ran-here").exists(), "the shell started in it");
    }

    /// KR-REQ-14.32: a directory that is there and cannot be entered is a start that fails, with
    /// the words of a directory that may not be entered, on Linux as on macOS, and the shell is not
    /// started in the home directory instead. Where the probe gets through, a mode stops nothing,
    /// and the case then stands down and says so.
    #[cfg(unix)]
    #[test]
    fn a_directory_that_is_there_and_cannot_be_entered_is_a_start_that_fails() {
        use std::os::unix::fs::PermissionsExt as _;

        let host = kr_ipc::testing::TempHost::create();
        let runtime = record_creations_in(host.root());
        let _entered = runtime.enter();
        let (work, home) = (host.root().join("work"), host.root().join("home"));
        std::fs::create_dir(&work).expect("the directory the shell is to start in");
        std::fs::create_dir(&home).expect("the home directory");
        let _restored = Searchable(work.clone());
        std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o000))
            .expect("that cannot be entered");
        let enforced = match std::fs::read_dir(&work) {
            Ok(_) => false,
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => true,
            Err(error) => panic!("the probe failed for a reason that is not the right: {error}"),
        };
        let mut command = crate::testing::posix_script(": > ran-here");
        command.cwd = work.display().to_string();
        command
            .environment
            .push(("HOME".to_owned(), home.display().to_string()));
        let mut pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
        let told = std::cell::Cell::new(None);
        let outcome = pty.launch(&command, |named_is_there| {
            told.set(Some(named_is_there));
            Ok(())
        });
        std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o700))
            .expect("it can be entered again");
        if !enforced {
            kr_ipc::testing::stand_down(
                "the assertions that a directory that is there and cannot be entered is a start \
                 that fails did not run: this account is not kept out of a directory by its mode",
            );
            return;
        }
        assert_eq!(told.get(), Some(true), "the directory is there");
        let Err(refused @ WorkerError::Pty { .. }) = outcome else {
            panic!("the start fails: {outcome:?}");
        };
        assert!(
            refused.to_string().contains("may not be entered"),
            "the words name the directory and not the system's own: {refused}"
        );
        let created = creations_in(host.root());
        assert!(
            created.is_empty(),
            "and no process was created, at home least of all: {created:?}"
        );
    }

    /// The shell has the terminal and nothing else of the worker's descriptors: one the worker
    /// holds open, with nothing to close it on exec, is not open in the shell, whether it was open
    /// low in the table, far up it, or is opened while the start is being admitted, above all the
    /// others. The shell lists what it has open, and the control is the terminal itself, which is.
    #[cfg(unix)]
    #[test]
    fn the_shell_inherits_no_descriptor_of_the_workers() {
        use std::os::fd::AsRawFd as _;

        let held = std::fs::File::open("/").expect("a descriptor of the worker's");
        // Numbers the shell and the program it lists with have none of their own at.
        let low =
            rustix::io::fcntl_dupfd_cloexec(&held, 100).expect("a descriptor low in the table");
        rustix::io::fcntl_setfd(&low, rustix::io::FdFlags::empty()).expect("left open on exec");
        let far = kr_ipc::testing::descriptor_far_up(&held);
        let mut pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
        let mut reader = pty.reader().expect("a reader");
        let command = crate::testing::posix_script(
            "printf '[terminal:'; [ -e /dev/fd/1 ] && printf yes; printf ']'; \
             printf '[open:'; ls /dev/fd | tr '\\n' ' '; printf '][done]'",
        );
        // Opened by the admission, which is after the descriptors were read, and above them all.
        let late = std::cell::RefCell::new(None);
        let mut shell = pty
            .launch(&command, |_| {
                // A good way above the others, which no fixed margin above the highest of them
                // would reach, or just above them where the table ends soon after.
                let opened = rustix::io::fcntl_dupfd_cloexec(&held, far.as_raw_fd() + 100)
                    .or_else(|_| rustix::io::fcntl_dupfd_cloexec(&held, far.as_raw_fd() + 1))
                    .expect("a descriptor above the others");
                rustix::io::fcntl_setfd(&opened, rustix::io::FdFlags::empty())
                    .expect("left open on exec");
                *late.borrow_mut() = Some(opened);
                Ok(())
            })
            .expect("launches");
        let seen = read_until(&pty, &mut reader, b"[done]");
        shell.wait().expect("waits");
        let seen = String::from_utf8_lossy(&seen);
        assert!(
            seen.contains("[terminal:yes]"),
            "the shell has the terminal: {seen:?}"
        );
        let open: Vec<i32> = seen
            .split("[open:")
            .nth(1)
            .and_then(|rest| rest.split(']').next())
            .expect("the shell listed what it has open")
            .split_whitespace()
            .filter_map(|number| number.parse().ok())
            .collect();
        assert!(
            !open.is_empty(),
            "the shell listed its descriptors: {seen:?}"
        );
        let late = late.borrow();
        let workers = [
            ("low", low.as_raw_fd()),
            ("far", far.as_raw_fd()),
            (
                "opened by the admission",
                late.as_ref().expect("opened").as_raw_fd(),
            ),
        ];
        for (which, number) in workers {
            assert!(
                !open.contains(&number),
                "the descriptor of the worker's that was {which}, {number}, is open in the shell: {open:?}"
            );
        }
    }

    #[test]
    fn resizing_is_validated_before_the_kernel_is_asked() {
        let mut pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
        assert!(matches!(
            pty.resize(Dimensions::new(0, 24)),
            Err(WorkerError::Dimensions(_))
        ));
        assert_eq!(pty.dimensions(), Dimensions::new(80, 24));
        pty.resize(Dimensions::new(100, 30)).expect("resizes");
        assert_eq!(pty.dimensions(), Dimensions::new(100, 30));
    }

    #[cfg(unix)]
    #[test]
    fn a_stop_request_reaches_the_shell_and_its_group() {
        let mut pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
        let mut shell = pty
            .launch(&crate::testing::posix_script("sleep 30"), |_| Ok(()))
            .expect("launches");
        shell.request_stop().expect("asks");
        let exit = shell.wait().expect("waits");
        assert!(exit.signalled(), "the shell ended on a signal");
    }

    #[cfg(unix)]
    #[test]
    fn a_shell_that_ignores_the_request_is_ended_by_force() {
        let mut pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
        let mut shell = pty
            .launch(
                &crate::testing::posix_script("trap '' TERM; while :; do sleep 1; done"),
                |_| Ok(()),
            )
            .expect("launches");
        shell.force_stop().expect("forces");
        let exit = shell.wait().expect("waits");
        assert!(exit.signalled());
    }

    #[cfg(unix)]
    #[test]
    fn signalling_a_shell_that_has_already_ended_succeeds() {
        let mut pty = Pty::open(Dimensions::new(80, 24)).expect("opens");
        let mut shell = pty
            .launch(&crate::testing::posix_script("exit 3"), |_| Ok(()))
            .expect("launches");
        let exit = shell.wait().expect("waits");
        assert_eq!(exit.code, 3);
        shell.request_stop().expect("asking again succeeds");
        shell.force_stop().expect("forcing again succeeds");
    }
}

/// What waiting on the terminal established.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Room {
    /// The terminal will take more input now.
    Ready,
    /// It will not yet. Nothing is wrong; the caller may look at its own state and wait again.
    NotYet,
    /// The terminal has gone, and nothing more will reach it.
    Gone,
}

/// A handle on the terminal that can be waited on until it will take more input.
///
/// The writer needs to know *when* the terminal will take more without being inside a write while
/// it finds out: a write that waits holds the bytes it was given in a system call, where nothing
/// can decide that the lease they belong to has ended. This waits instead, so a takeover reaches a
/// waiting writer at once and the bytes it was holding are abandoned rather than delivered.
#[cfg(unix)]
#[derive(Debug)]
pub struct InputWaiter {
    handle: std::os::fd::OwnedFd,
}

#[cfg(unix)]
impl InputWaiter {
    /// Builds a waiter for a terminal, or `None` when it has no descriptor to wait on.
    fn of(master: &dyn MasterPty) -> Option<Self> {
        let raw = master.as_raw_fd()?;
        Some(Self {
            handle: descriptor::duplicate(raw)?,
        })
    }

    /// Waits until the terminal will take more input, or until `timeout` passes.
    #[must_use]
    pub fn wait(&self, timeout: std::time::Duration) -> Room {
        wait_for(&self.handle, rustix::event::PollFlags::OUT, timeout)
    }
}

/// A handle on the terminal that can be waited on until the application has written something.
#[cfg(unix)]
#[derive(Debug)]
pub struct OutputWaiter {
    handle: std::os::fd::OwnedFd,
}

#[cfg(unix)]
impl OutputWaiter {
    /// Builds a waiter for a terminal, or `None` when it has no descriptor to wait on.
    fn of(master: &dyn MasterPty) -> Option<Self> {
        let raw = master.as_raw_fd()?;
        Some(Self {
            handle: descriptor::duplicate(raw)?,
        })
    }

    /// Waits until the terminal has output to read, or until `timeout` passes.
    #[must_use]
    pub fn wait(&self, timeout: std::time::Duration) -> Room {
        wait_for(&self.handle, rustix::event::PollFlags::IN, timeout)
    }
}

/// Waits for one direction of a terminal to be usable.
#[cfg(unix)]
fn wait_for(
    handle: &std::os::fd::OwnedFd,
    interest: rustix::event::PollFlags,
    timeout: std::time::Duration,
) -> Room {
    use std::os::fd::AsFd as _;

    let handle = handle.as_fd();
    let mut fds = [rustix::event::PollFd::new(&handle, interest)];
    let timeout = deadline(timeout);
    match rustix::event::poll(&mut fds, Some(&timeout)) {
        // Interrupted, or nothing happened before the deadline. Neither says the terminal is ready,
        // and neither says it never will be; the caller looks at its own state and asks again.
        Ok(0) | Err(rustix::io::Errno::INTR) => Room::NotYet,
        Ok(_) => {
            let ready = fds[0].revents();
            if ready.intersects(
                rustix::event::PollFlags::HUP
                    | rustix::event::PollFlags::ERR
                    | rustix::event::PollFlags::NVAL,
            ) {
                // A terminal whose other side has gone still has what it was written: output that
                // is there to be read is read before this is called an ending.
                if interest.contains(rustix::event::PollFlags::IN)
                    && ready.contains(rustix::event::PollFlags::IN)
                {
                    Room::Ready
                } else {
                    Room::Gone
                }
            } else if ready.contains(interest) {
                Room::Ready
            } else {
                Room::NotYet
            }
        }
        Err(_) => Room::Gone,
    }
}

/// Expresses a wait the way the system call wants it.
///
/// Whole seconds and the nanoseconds left over. A nanosecond field of a second or more is not a
/// duration this call accepts: it is refused, and a refusal reads as a terminal that has gone, which
/// would stop a session's output for good the first time its application paused.
#[cfg(unix)]
fn deadline(timeout: std::time::Duration) -> rustix::event::Timespec {
    rustix::event::Timespec {
        tv_sec: i64::try_from(timeout.as_secs()).unwrap_or(i64::MAX),
        tv_nsec: i64::from(timeout.subsec_nanos()),
    }
}

/// Opens the slave end of a terminal for the shell.
///
/// The terminal library keeps the end it opened to itself, and a shell started by this host needs
/// one of its own. Linux hands it over from the master, which does not depend on the terminal's
/// name being visible where this runs; where the master will not, and on the other systems, it is
/// opened by the name the master reports. It is not made the opening process's controlling
/// terminal, which is the shell's to be.
///
/// # Errors
///
/// Returns [`WorkerError::Pty`] when the terminal gives no end and reports no name that opens.
#[cfg(unix)]
fn open_slave(master: &dyn MasterPty) -> Result<std::os::fd::OwnedFd> {
    const OPERATION: &str = "open the slave end of the pseudo-terminal";
    #[cfg(target_os = "linux")]
    if let Some(master) = master.as_raw_fd().and_then(descriptor::duplicate)
        && let Ok(slave) = rustix::pty::ioctl_tiocgptpeer(
            &master,
            rustix::pty::OpenptFlags::RDWR
                | rustix::pty::OpenptFlags::NOCTTY
                | rustix::pty::OpenptFlags::CLOEXEC,
        )
    {
        return Ok(slave);
    }
    let name = master
        .tty_name()
        .ok_or_else(|| WorkerError::pty(OPERATION, "the terminal reports no name"))?;
    rustix::fs::open(
        &name,
        rustix::fs::OFlags::RDWR | rustix::fs::OFlags::NOCTTY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(|error| WorkerError::pty(OPERATION, error))
}

/// Puts a terminal into the mode where it answers rather than waits.
///
/// # Errors
///
/// Returns [`WorkerError::Pty`] when the terminal's descriptor cannot be found, duplicated or
/// changed. A terminal left in the mode where a read waits would hold the read loop inside a read
/// for as long as nothing arrived, and a closing session's measure of what has been read with it,
/// so such a terminal is refused rather than used.
#[cfg(unix)]
fn answer_rather_than_wait(master: &dyn MasterPty) -> Result<()> {
    const OPERATION: &str = "make the pseudo-terminal answer rather than wait";
    let raw = master
        .as_raw_fd()
        .ok_or_else(|| WorkerError::pty(OPERATION, "the terminal has no descriptor"))?;
    let handle = descriptor::duplicate(raw)
        .ok_or_else(|| WorkerError::pty(OPERATION, "its descriptor could not be duplicated"))?;
    let flags =
        rustix::fs::fcntl_getfl(&handle).map_err(|error| WorkerError::pty(OPERATION, error))?;
    rustix::fs::fcntl_setfl(&handle, flags | rustix::fs::OFlags::NONBLOCK)
        .map_err(|error| WorkerError::pty(OPERATION, error))
}

/// Waiting for the terminal's output, which on Windows is waiting for the read that was started.
#[cfg(windows)]
pub use crate::windows::conpty::OutputWaiter;

/// Builds a Windows command line the way the operating system takes one apart again.
///
/// An argument is quoted when it is empty or contains a space, a tab or a quotation mark. Inside
/// the quotes the rule is the documented inverse of how a program's own argument parser reads it
/// back: a run of `n` backslashes before a quotation mark is written as `2n + 1` of them, a run
/// before the closing quote as `2n`, and a run anywhere else exactly as it is. A path is mostly
/// backslashes, so a version of this that dropped them would start the wrong program or none.
///
/// That is the reading of the Microsoft C runtime, which almost every Windows program uses, and a
/// program that takes its command line apart itself can read it otherwise. A program built on
/// MSYS2, such as the `sh.exe` Git for Windows installs, reads a pair of backslashes inside quotes
/// as one backslash unless a quotation mark follows, so an argument that is quoted and holds `\\`
/// reaches it with one where two were given. The backslashes of an argument that is not quoted, and
/// those that come before a quotation mark or before the closing quote, are read the same by both.
/// A script for such a shell therefore writes a backslash it needs as the octal escape `\134`.
///
/// It lives here rather than beside the console it is for, so that it can be tested on a machine
/// that cannot run Windows: the rule is a string rule and has nothing of the platform in it. The
/// control daemon's Windows supervisor quotes the command its scheduled task runs with it too, so
/// there is one rule for every command line this host writes.
#[must_use]
pub fn command_line(argv: &[std::ffi::OsString]) -> String {
    let mut line = String::new();
    for argument in argv {
        if !line.is_empty() {
            line.push(' ');
        }
        let argument = argument.to_string_lossy();
        if !argument.is_empty() && !argument.contains([' ', '\t', '"']) {
            line.push_str(&argument);
            continue;
        }
        line.push('"');
        let mut backslashes = 0_usize;
        for character in argument.chars() {
            match character {
                '\\' => backslashes += 1,
                '"' => {
                    for _ in 0..=backslashes.saturating_mul(2) {
                        line.push('\\');
                    }
                    backslashes = 0;
                    line.push('"');
                }
                _ => {
                    for _ in 0..backslashes {
                        line.push('\\');
                    }
                    backslashes = 0;
                    line.push(character);
                }
            }
        }
        for _ in 0..backslashes.saturating_mul(2) {
            line.push('\\');
        }
        line.push('"');
    }
    line
}

/// A waiter for room in a terminal whose writes answer rather than wait.
///
/// A pipe has nothing to wait on for room: what knows whether there is any is the write itself, and
/// in this mode it answers. So this waits a little and says to ask again, which is what turns a
/// writer that would spin into one that comes back shortly. A terminal that has gone is reported by
/// the write rather than here, because the write is the thing that finds out.
#[cfg(windows)]
#[derive(Debug)]
pub struct InputWaiter {}

#[cfg(windows)]
impl InputWaiter {
    /// Builds the waiter. Every terminal on this platform has one.
    const fn of(_master: &dyn MasterPty) -> Option<Self> {
        Some(Self {})
    }

    /// Waits `timeout` and says the writer may ask the terminal again.
    #[must_use]
    pub fn wait(&self, timeout: std::time::Duration) -> Room {
        std::thread::sleep(timeout);
        Room::Ready
    }
}

/// The place in this crate that borrows a descriptor the terminal library owns.
///
/// The workspace forbids unsafe code; this crate denies it and relaxes the rule here, because
/// duplicating a descriptor the terminal owns has no safe form: the terminal library hands out a
/// raw number and nothing else.
#[cfg(unix)]
mod descriptor {
    #![expect(
        unsafe_code,
        reason = "duplicating a descriptor the terminal owns has no safe form"
    )]

    /// Duplicates a descriptor the caller keeps open for at least the length of this call.
    ///
    /// The duplicate is closed when a program is run, so that no program this worker starts holds
    /// the terminal's master.
    pub fn duplicate(raw: std::os::fd::RawFd) -> Option<std::os::fd::OwnedFd> {
        // SAFETY: `raw` is the terminal's own master descriptor, which the `Pty` that produced it
        // holds open, and this borrow lives no longer than this call. The duplicate it makes is a
        // descriptor of its own, closed when it is dropped.
        let borrowed = unsafe { std::os::fd::BorrowedFd::borrow_raw(raw) };
        rustix::io::fcntl_dupfd_cloexec(borrowed, 0).ok()
    }
}
